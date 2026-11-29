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
