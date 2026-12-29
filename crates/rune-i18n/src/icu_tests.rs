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

#[test]
fn nested_plural_and_selectordinal_quote_hash_with_braces() {
    let en = LocaleFormats::new("en");

    // Quoted `'#}'` inside a nested plural must not close the enclosing `select` branch, while
    // `'#` after the plural closes remains literal outside plural context.
    let tpl = "{g, select, a {{n, plural, one {'#}' item} other {# items}} tail '#} other {none}}";
    assert!(validate_icu(tpl).is_ok());
    assert_eq!(
        en.format_icu(tpl, &[("g", Arg::Select("a")), ("n", Arg::Plural(1))]),
        "#} item tail '#"
    );
    assert_eq!(
        en.format_icu(tpl, &[("g", Arg::Select("a")), ("n", Arg::Plural(2))]),
        "2 items tail '#"
    );
    assert_eq!(
        en.format_icu(tpl, &[("g", Arg::Select("other")), ("n", Arg::Plural(1))]),
        "none"
    );

    let ord_tpl = "{g, select, other {{ café , selectordinal , one {'#}' {{name}}} other {#th}}}}";
    assert!(validate_icu(ord_tpl).is_ok());
    assert_eq!(
        en.format_icu(
            ord_tpl,
            &[("g", Arg::Select("other")), ("café", Arg::Plural(1)), ("name", Arg::Text("Ada"))],
        ),
        "#} Ada"
    );
    assert_eq!(
        en.format_icu(
            ord_tpl,
            &[("g", Arg::Select("other")), ("café", Arg::Plural(4)), ("name", Arg::Text("Ada"))],
        ),
        "4th"
    );

    // A `select` nested inside a `plural` keeps plural `#` quoting active.
    let sel_in_plural = "{n, plural, one {{g, select, a {'#}'} other {#}}} other {#}}";
    assert!(validate_icu(sel_in_plural).is_ok());
    assert_eq!(
        en.format_icu(sel_in_plural, &[("n", Arg::Plural(1)), ("g", Arg::Select("a"))]),
        "#}"
    );

    let esc = "{g, select, other {{n, plural, one {'#''}'} other {#}}}}";
    assert!(validate_icu(esc).is_ok());
    assert_eq!(en.format_icu(esc, &[("g", Arg::Select("other")), ("n", Arg::Plural(1))]), "#'}");

    let db = "{g, select, other {{{name}} {n, plural, one {'#}'} other {#}}}}";
    assert!(validate_icu(db).is_ok());
    assert_eq!(
        en.format_icu(
            db,
            &[("g", Arg::Select("other")), ("name", Arg::Text("Ada")), ("n", Arg::Plural(1))],
        ),
        "Ada #}"
    );

    let top_plural = "{n, plural, one {'#}'} other {#}}";
    assert_eq!(super::find_matching_brace(top_plural, 0, false), Some(top_plural.len() - 1));
    assert!(validate_icu("{g, select, other {{n, plural, one {'#}}}}").is_err());

    // Literal branch-body text that resembles an ICU header must not enter plural quoting.
    let fake_plural = "{g, select, other {n, plural, '#}}";
    assert!(validate_icu(fake_plural).is_ok());
    assert_eq!(en.format_icu(fake_plural, &[("g", Arg::Select("other"))]), "n, plural, '#");
    assert_eq!(super::find_matching_brace(fake_plural, 0, false), Some(fake_plural.len() - 1));

    let nested_fake = "{g, select, other {{m, select, other {n, plural, '#}}}}";
    assert!(validate_icu(nested_fake).is_ok());
    assert_eq!(
        en.format_icu(nested_fake, &[("g", Arg::Select("other")), ("m", Arg::Select("other"))]),
        "n, plural, '#"
    );

    // Literal `x, select, a ` inside a plural branch body leaves `{'#}` as a simple placeholder.
    let fake_select = "{n, plural, other {x, select, a {'#}}}";
    assert!(validate_icu(fake_select).is_ok());
    assert_eq!(
        en.format_icu(fake_select, &[("n", Arg::Plural(2)), ("'#", Arg::Text("OK"))]),
        "x, select, a OK"
    );

    // Apostrophe immediately before a branch `{` in a selector list stays part of the selector.
    let apos_sel = "{k, select, other {{g, select, a'{x} other {y}}}}";
    assert!(validate_icu(apos_sel).is_ok());
    assert_eq!(
        en.format_icu(apos_sel, &[("k", Arg::Select("other")), ("g", Arg::Select("a'"))]),
        "x"
    );

    assert!(matches!(super::brace::parse_block_header("{n, plural, other {#}}", 0), Some((super::BlockKind::Plural, _))));
    assert!(matches!(super::brace::parse_block_header("{ n , selectordinal , other {#}}", 0), Some((super::BlockKind::SelectOrdinal, _))));
    assert!(matches!(super::brace::parse_block_header("{café, plural, other {#}}", 0), Some((super::BlockKind::Plural, _))));
    assert!(matches!(super::brace::parse_block_header("{n, select, other {x}}", 0), Some((super::BlockKind::Select, _))));
    assert!(super::brace::parse_block_header("{{n, plural, other {#}}}", 0).is_none());
    assert!(super::brace::parse_block_header("{, plural, other {#}}", 0).is_none());
    assert!(super::brace::parse_block_header("{n, plural}", 0).is_none());
    assert!(super::brace::parse_block_header("plain", 0).is_none());
    assert!(super::brace::parse_block_header("{", 1).is_none());
    assert_eq!(super::find_matching_branch_brace(" other {x, select, a {'#}}", 7, true), Some(25));
    assert_eq!(super::find_matching_brace("{'#}", 0, true), Some(3));
    assert!(super::find_matching_brace("{", usize::MAX, false).is_none());
    assert!(super::find_matching_branch_brace("{", usize::MAX, false).is_none());
}

#[test]
fn exact_u64_and_decimal_plural_selectors() {
    let en = LocaleFormats::new("en");
    let tpl = "{n, plural, =-9223372036854775808 {min} =0 {zero} =9223372036854775808 {mid} =18446744073709551615 {max} other {other}}";
    assert!(validate_icu(tpl).is_ok());
    assert!(validate_icu("{n, plural, =18446744073709551616 {x} other {o}}").is_err());
    assert!(validate_icu("{n, plural, =-9223372036854775809 {x} other {o}}").is_err());
    assert!(validate_icu("{n, plural, = {x} other {o}}").is_err());
    assert!(validate_icu("{n, plural, =1.5 {x} other {o}}").is_err());

    assert_eq!(en.format_icu(tpl, &[("n", Arg::Plural(0))]), "zero");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Plural(i64::MAX as u64))]), "other");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Plural(i64::MAX as u64 + 1))]), "mid");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Plural(u64::MAX))]), "max");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Int(i64::MIN))]), "min");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Int(-1))]), "other");

    for (raw, expected) in [
        ("18446744073709551615.00", "max"),
        ("009223372036854775808.0", "mid"),
        ("-9223372036854775808.0", "min"),
        ("-0.00", "zero"),
        ("+0.0", "zero"),
        ("-18446744073709551615", "other"),
        ("18446744073709551615.5", "other"),
        ("-0.5", "other"),
        ("18446744073709551616", "other"),
    ] {
        let d: crate::Decimal = raw.parse().expect("parse decimal");
        assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d))]), expected, "raw={raw}");
    }

    let neg_zero_tpl = "{n, plural, =-0 {nz} other {o}}";
    assert!(validate_icu(neg_zero_tpl).is_ok());
    let neg_zero: crate::Decimal = "-0.00".parse().expect("parse -0.00");
    let pos_zero: crate::Decimal = "+0.0".parse().expect("parse +0.0");
    assert_eq!(en.format_icu(neg_zero_tpl, &[("n", Arg::Plural(0))]), "nz");
    assert_eq!(en.format_icu(neg_zero_tpl, &[("n", Arg::Plural(1))]), "o");
    assert_eq!(en.format_icu(neg_zero_tpl, &[("n", Arg::Int(0))]), "nz");
    assert_eq!(en.format_icu(neg_zero_tpl, &[("n", Arg::Decimal(&neg_zero))]), "nz");
    assert_eq!(en.format_icu(neg_zero_tpl, &[("n", Arg::Decimal(&pos_zero))]), "nz");

    let off_tpl = "{n, plural, offset:1 =18446744073709551615 {max} other {other}}";
    let dec_max: crate::Decimal = "18446744073709551615.0".parse().expect("parse u64::MAX");
    assert_eq!(en.format_icu(off_tpl, &[("n", Arg::Plural(u64::MAX))]), "max");
    assert_eq!(en.format_icu(off_tpl, &[("n", Arg::Decimal(&dec_max))]), "max");
}

#[test]
fn large_offset_plural_and_decimal_ordinal_reduction() {
    let ru = LocaleFormats::new("ru");
    let fr = LocaleFormats::new("fr");
    let en = LocaleFormats::new("en");

    // `i64::MIN - 9223372036854775813 = -18446744073709551621` exceeds `u64::MAX` in magnitude.
    assert_eq!(
        ru.format_icu(
            "{n, plural, offset:9223372036854775813 one {one} few {few} many {many} other {other}}",
            &[("n", Arg::Int(i64::MIN))],
        ),
        "one"
    );
    assert_eq!(
        ru.format_icu(
            "{n, plural, offset:9223372036854775814 one {one} few {few} many {many} other {other}}",
            &[("n", Arg::PluralSigned(i64::MIN))],
        ),
        "few"
    );
    assert_eq!(
        en.format_icu(
            "{n, selectordinal, offset:9223372036854775813 one {#st} two {#nd} few {#rd} other {#th}}",
            &[("n", Arg::Int(i64::MIN))],
        ),
        "-18,446,744,073,709,551,621st"
    );
    assert_eq!(
        en.format_icu(
            "{n, selectordinal, offset:9223372036854775815 one {one} two {two} few {few} other {other}}",
            &[("n", Arg::Int(i64::MIN))],
        ),
        "few"
    );
    assert_eq!(
        fr.format_icu(
            "{n, plural, offset:9223372036855224192 one {one} many {many} other {other}}",
            &[("n", Arg::Int(i64::MIN))],
        ),
        "many"
    );

    let ord = "{n, selectordinal, one {st} two {nd} few {rd} other {th}}";
    for (raw, expected) in [
        ("18446744073709551621", "st"),
        ("18446744073709551622.00", "nd"),
        ("-100000000000000000023.0", "rd"),
        ("100000000000000000011", "th"),
        ("18446744073709551621.5", "th"),
        ("0000000000000000000000000000.00", "th"),
    ] {
        let d: crate::Decimal = raw.parse().expect("parse decimal");
        assert_eq!(en.format_icu(ord, &[("n", Arg::Decimal(&d))]), expected, "raw={raw}");
    }
    let d_off: crate::Decimal = "100000000000000000002.00".parse().expect("parse offset decimal");
    assert_eq!(
        en.format_icu(
            "{n, selectordinal, offset:1 one {st} two {nd} few {rd} other {th}}",
            &[("n", Arg::Decimal(&d_off))],
        ),
        "st"
    );

    assert_eq!(super::reduce_u128_for_plural(0), 0);
    assert_eq!(super::reduce_u128_for_plural(u128::from(u64::MAX)), u64::MAX);
    assert_eq!(super::reduce_u128_for_plural(u128::from(u64::MAX) + 1), 1_551_616);
    assert_eq!(super::reduce_u128_for_plural(18_446_744_073_710_000_000), 1_000_000);

    assert_eq!(super::reduce_integral_decimal_for_ordinal("0"), Some(0));
    assert_eq!(super::reduce_integral_decimal_for_ordinal("-0.00"), Some(0));
    assert_eq!(super::reduce_integral_decimal_for_ordinal("+000000000000000000000042.0"), Some(42));
    assert_eq!(
        super::reduce_integral_decimal_for_ordinal("9999999999999999999"),
        Some(9_999_999_999_999_999_999)
    );
    assert_eq!(super::reduce_integral_decimal_for_ordinal("10000000000000000000"), Some(1_000_000));
    assert_eq!(
        super::reduce_integral_decimal_for_ordinal("-100000000000000000001.000"),
        Some(1_000_001)
    );
    for bad in ["", " ", "-", "+", ".", ".0", "1.", "1.5", "1e2", "1.0E3", "12a", "--1", "1.0.0"] {
        assert_eq!(super::reduce_integral_decimal_for_ordinal(bad), None, "bad={bad:?}");
    }
}

#[test]
fn unclosed_braces_do_not_rescan_quadratically() {
    let mut tpl = "{".repeat(20_000);
    tpl.push('}');
    assert_eq!(crate::render(&tpl, &[]), tpl);
    assert_eq!(crate::render("{{a} {{b}} {{}}{{c}}", &[("b", &"B"), ("c", &"C")]), "{{a} B {{}}C");

    let fmt = LocaleFormats::new("en");
    let unclosed = "{a,select,x{".repeat(4_000);
    assert_eq!(fmt.format_icu(&unclosed, &[]), unclosed);

    let with_tail = format!("{unclosed}{{name}}");
    let expected = format!("{unclosed}Ada");
    assert_eq!(fmt.format_icu(&with_tail, &[("name", Arg::Text("Ada"))]), expected);

    let with_single_close = format!("{unclosed}}}");
    assert_eq!(fmt.format_icu(&with_single_close, &[]), with_single_close);

    let many_open = format!("{}}}", "{".repeat(20_000));
    assert_eq!(fmt.format_icu(&many_open, &[]), many_open);
}

#[test]
fn text_arg_plural_and_exact_matches() {
    let en = LocaleFormats::new("en");
    let tpl = "{count, plural, =0 {nobody} one {# person} other {# people}}";
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("0"))]), "nobody");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("-0"))]), "nobody");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("00"))]), "nobody");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("1"))]), "1 person");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("-1"))]), "-1 person");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("01"))]), "01 person");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("2"))]), "2 people");
    assert_eq!(en.format_icu(tpl, &[("count", Arg::Text("1000"))]), "1000 people");

    let bounds = "{n, plural, =-9223372036854775808 {min} =-1 {neg1} =-0 {zero} =9223372036854775808 {mid} =18446744073709551615 {max} other {#}}";
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("-9223372036854775808"))]), "min");
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("-1"))]), "neg1");
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("0"))]), "zero");
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("-0"))]), "zero");
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("9223372036854775808"))]), "mid");
    assert_eq!(en.format_icu(bounds, &[("n", Arg::Text("18446744073709551615"))]), "max");
    assert_eq!(
        en.format_icu(bounds, &[("n", Arg::Text("18446744073709551616"))]),
        "18446744073709551616"
    );

    let pl = LocaleFormats::new("pl");
    let pl_tpl = "{n, plural, one {# plik} few {# pliki} many {# plików} other {# pliku}}";
    assert_eq!(pl.format_icu(pl_tpl, &[("n", Arg::Text("1"))]), "1 plik");
    assert_eq!(pl.format_icu(pl_tpl, &[("n", Arg::Text("2"))]), "2 pliki");
    assert_eq!(pl.format_icu(pl_tpl, &[("n", Arg::Text("5"))]), "5 plików");
    assert_eq!(pl.format_icu(pl_tpl, &[("n", Arg::Text("22"))]), "22 pliki");
}

#[test]
fn text_arg_selectordinal_offset_and_wide_integers() {
    let en = LocaleFormats::new("en");
    let de = LocaleFormats::new("de");
    let ru = LocaleFormats::new("ru");

    let ord = "{rank, selectordinal, =1 {first} one {#st} two {#nd} few {#rd} other {#th}}";
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("1"))]), "first");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("2"))]), "2nd");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("3"))]), "3rd");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("4"))]), "4th");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("12"))]), "12th");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("21"))]), "21st");
    assert_eq!(en.format_icu(ord, &[("rank", Arg::Text("23"))]), "23rd");

    let off = "{count, plural, offset:1 =0 {nobody} =1 {you} one {you and {g, select, other {# other}}} other {you and # others}}";
    assert_eq!(en.format_icu(off, &[("count", Arg::Text("0"))]), "nobody");
    assert_eq!(en.format_icu(off, &[("count", Arg::Text("1"))]), "you");
    assert_eq!(en.format_icu(off, &[("count", Arg::Text("2"))]), "you and 1 other");
    assert_eq!(en.format_icu(off, &[("count", Arg::Text("3"))]), "you and 2 others");
    assert_eq!(en.format_icu(off, &[("count", Arg::Text("1001"))]), "you and 1,000 others");
    assert_eq!(de.format_icu(off, &[("count", Arg::Text("1001"))]), "you and 1.000 others");

    let neg_cross = "{n, plural, offset:2 one {# delta} other {# deltas}}";
    assert_eq!(en.format_icu(neg_cross, &[("n", Arg::Text("1"))]), "-1 delta");

    let ord_off = "{n, selectordinal, offset:1 one {#st} two {#nd} few {#rd} other {#th}}";
    assert_eq!(en.format_icu(ord_off, &[("n", Arg::Text("2"))]), "1st");
    assert_eq!(en.format_icu(ord_off, &[("n", Arg::Text("3"))]), "2nd");

    // Exact match still runs before `offset:1` at `u64::MAX`.
    assert_eq!(
        en.format_icu(
            "{n, plural, offset:1 =18446744073709551615 {max} other {other}}",
            &[("n", Arg::Text("18446744073709551615"))],
        ),
        "max"
    );

    // Wide integers beyond `i64::MIN..=u64::MAX` (and `i64::MIN` with a large offset).
    assert_eq!(
        ru.format_icu(
            "{n, plural, one {# one} few {# few} many {# many} other {# other}}",
            &[("n", Arg::Text("18446744073709551621"))],
        ),
        "18446744073709551621 one"
    );
    assert_eq!(
        en.format_icu(ord, &[("rank", Arg::Text("-100000000000000000023"))]),
        "-100000000000000000023rd"
    );
    assert_eq!(
        en.format_icu(
            "{n, selectordinal, offset:1 one {st} two {nd} few {rd} other {th}}",
            &[("n", Arg::Text("100000000000000000002"))],
        ),
        "st"
    );
    assert_eq!(
        en.format_icu(
            "{n, selectordinal, offset:9223372036854775813 one {#st} two {#nd} few {#rd} other {#th}}",
            &[("n", Arg::Text("-9223372036854775808"))],
        ),
        "-18,446,744,073,709,551,621st"
    );
}

#[test]
fn text_arg_non_integer_and_select_fall_back_to_other() {
    let en = LocaleFormats::new("en");
    let de = LocaleFormats::new("de");
    let fr = LocaleFormats::new("fr");
    let tpl = "{n, plural, =0 {zero} =1 {exact-one} one {one:#} other {other:#}}";
    let off_tpl = "{n, plural, offset:1 =1 {exact-one} one {one:#} other {other:#}}";

    for raw in [
        "", "-", "--1", "+1", " 1", "1 ", "1.0", "1.000", "1.234", "1.5", "1,000", "1,5", "0.0",
        "12a", "1e2", "many", "\u{0661}",
    ] {
        let expected = format!("other:{raw}");
        assert_eq!(en.format_icu(tpl, &[("n", Arg::Text(raw))]), expected, "en raw={raw:?}");
        assert_eq!(de.format_icu(tpl, &[("n", Arg::Text(raw))]), expected, "de raw={raw:?}");
        assert_eq!(fr.format_icu(tpl, &[("n", Arg::Text(raw))]), expected, "fr raw={raw:?}");
        assert_eq!(en.format_icu(off_tpl, &[("n", Arg::Text(raw))]), expected, "off raw={raw:?}");
    }

    assert_eq!(en.format_icu(tpl, &[("n", Arg::Select("0"))]), "other:0");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Select("1"))]), "other:1");
}
