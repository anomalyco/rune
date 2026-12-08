use crate::catalog::{Catalog, Key, LocaleInfo, Messages, PluralKey};
use crate::format::{Formats, PluralCategory};
use crate::i18n::I18n;

#[test]
fn empty_catalog_falls_back_to_root_locale_without_panicking() {
    static EMPTY: Catalog = Catalog::new(&[], &[], &[], &[], &[]);
    let i18n = I18n::new(&EMPTY);
    let root = Formats::root();

    let info = i18n.info();
    assert_eq!(info.id(), "und");
    assert_eq!(info.tag(), "und");
    assert_eq!(info.label(), "und");
    assert!(!info.rtl());

    assert_eq!(i18n.integer(1234), root.integer(1234));
    assert_eq!(i18n.decimal(1234.5, 2), root.decimal_to(1234.5, 2));
    assert_eq!(i18n.list(&["a", "b", "c"]), root.list(["a", "b", "c"].into_iter()));
    assert_eq!(i18n.list_or(&["a", "b", "c"]), root.list_or(["a", "b", "c"].into_iter()));
    assert_eq!(i18n.plural_category(1), root.plural(1));
    assert_eq!(i18n.plural_category(2), root.plural(2));
    assert_eq!(i18n.plural(PluralKey(0), 1), "");
    assert_eq!(i18n.plural_format(PluralKey(0), 1, &[]), "");
    assert_eq!(i18n.text(Key(0)), "");
    assert!(!i18n.set_locale(0));
    assert_eq!(i18n.negotiate(["en"]), 0);
}

#[test]
fn nonempty_catalog_uses_current_locale_info_and_formats() {
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("de", "de", "Deutsch", false),
    ];
    static MESSAGES: [Messages; 2] = [Messages::new("", &[]), Messages::new("", &[])];
    static CATALOG: Catalog = Catalog::new(&[], &[], &[], &LOCALES, &MESSAGES);
    let i18n = I18n::new(&CATALOG);

    assert_eq!(i18n.info().tag(), "en");
    assert_eq!(i18n.integer(1234), "1,234");
    assert_eq!(i18n.decimal(1.5, 2), "1.5");
    assert_eq!(i18n.plural_category(1), PluralCategory::One);
    assert_eq!(i18n.plural_category(2), PluralCategory::Other);

    assert!(i18n.set_locale(1));
    assert_eq!(i18n.info().tag(), "de");
    assert_eq!(i18n.integer(1234), "1.234");
    assert_eq!(i18n.decimal(1.5, 2), "1,5");
}

const fn span(start: u32, len: u32) -> [u8; 8] {
    let s = start.to_le_bytes();
    let l = len.to_le_bytes();
    [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
}

const MISSING: [u8; 8] = span(u32::MAX, 0);

#[test]
fn plural_form_prefers_current_locale_other_before_source_locale() {
    // Keys (sorted): 0 = items.few, 1 = items.many, 2 = items.one, 3 = items.other
    static KEYS: [&str; 4] = ["items.few", "items.many", "items.one", "items.other"];
    static PLURALS: [&str; 1] = ["items"];
    // [Zero, One, Two, Few, Many, Other]
    static FORMS: [[u32; 6]; 1] = [[u32::MAX, 2, u32::MAX, 0, 1, 3]];
    static LOCALES: [LocaleInfo; 4] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ru_no_one", "ru", "Russian (other+few+many)", false),
        LocaleInfo::new("ru_few_only", "ru", "Russian (few only)", false),
        LocaleInfo::new("ru_empty", "ru", "Russian (untranslated)", false),
    ];

    // en: items.one = "1 item", items.other = "{{count}} items"
    static EN_TEXT: &str = "1 item{{count}} items";
    static EN_SPANS: [[u8; 8]; 4] = [MISSING, MISSING, span(0, 6), span(6, 15)];

    // ru_no_one: omits items.one, translates few/many/other
    static RU1_TEXT: &str = "ru-fewru-manyru-other";
    static RU1_SPANS: [[u8; 8]; 4] = [span(0, 6), span(6, 7), MISSING, span(13, 8)];

    // ru_few_only: translates ONLY items.few (no items.other, no items.one)
    static RU2_TEXT: &str = "ru-few";
    static RU2_SPANS: [[u8; 8]; 4] = [span(0, 6), MISSING, MISSING, MISSING];

    // ru_empty: untranslated
    static RU3_SPANS: [[u8; 8]; 4] = [MISSING, MISSING, MISSING, MISSING];

    static MESSAGES: [Messages; 4] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::new(RU1_TEXT, RU1_SPANS.as_flattened()),
        Messages::new(RU2_TEXT, RU2_SPANS.as_flattened()),
        Messages::new("", RU3_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);
    let key = PluralKey::named(&PLURALS, "items");
    let i18n = I18n::new(&CATALOG);

    // Source locale (en): (0, category) -> (0, Other)
    assert_eq!(i18n.plural_form(key, PluralCategory::One), "1 item");
    assert_eq!(i18n.plural_form(key, PluralCategory::Other), "{{count}} items");
    assert_eq!(i18n.plural_form(key, PluralCategory::Few), "{{count}} items");
    assert_eq!(i18n.plural(key, 1), "1 item");
    assert_eq!(i18n.plural(key, 3), "{{count}} items");

    // Target locale with other/few/many but missing one:
    // One and Zero must use current-locale Other, NOT English items.one!
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.plural_form(key, PluralCategory::One), "ru-other");
    assert_eq!(i18n.plural_form(key, PluralCategory::Zero), "ru-other");
    assert_eq!(i18n.plural_form(key, PluralCategory::Few), "ru-few");
    assert_eq!(i18n.plural_form(key, PluralCategory::Many), "ru-many");
    assert_eq!(i18n.plural_form(key, PluralCategory::Other), "ru-other");
    assert_eq!(i18n.plural(key, 1), "ru-other");
    assert_eq!(i18n.plural(key, 21), "ru-other");
    assert_eq!(i18n.plural(key, 3), "ru-few");
    assert_eq!(i18n.plural(key, 5), "ru-many");
    assert_eq!(i18n.plural_format(key, 1, &[]), "ru-other");

    // Target locale with ONLY few (missing both one and other):
    // Few -> (current, Few); One -> (source, One); Many -> (source, Other).
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.plural_form(key, PluralCategory::Few), "ru-few");
    assert_eq!(i18n.plural_form(key, PluralCategory::One), "1 item");
    assert_eq!(i18n.plural_form(key, PluralCategory::Many), "{{count}} items");
    assert_eq!(i18n.plural_form(key, PluralCategory::Other), "{{count}} items");

    // Completely untranslated target locale: (source, category) -> (source, Other)
    assert!(i18n.set_locale(3));
    assert_eq!(i18n.plural_form(key, PluralCategory::One), "1 item");
    assert_eq!(i18n.plural_form(key, PluralCategory::Few), "{{count}} items");
    assert_eq!(i18n.plural_form(key, PluralCategory::Other), "{{count}} items");
}

#[test]
fn plural_form_returns_base_name_when_neither_locale_defines_any_form() {
    static KEYS: [&str; 2] = ["widgets.one", "widgets.other"];
    static PLURALS: [&str; 1] = ["widgets"];
    static FORMS: [[u32; 6]; 1] = [[u32::MAX, 0, u32::MAX, u32::MAX, u32::MAX, 1]];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("de", "de", "Deutsch", false),
    ];
    static EMPTY_SPANS: [[u8; 8]; 2] = [MISSING, MISSING];
    static MESSAGES: [Messages; 2] = [
        Messages::new("", EMPTY_SPANS.as_flattened()),
        Messages::new("", EMPTY_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);
    let key = PluralKey::named(&PLURALS, "widgets");
    let i18n = I18n::new(&CATALOG);

    assert_eq!(i18n.plural_form(key, PluralCategory::One), "widgets");
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.plural_form(key, PluralCategory::One), "widgets");
    assert_eq!(i18n.plural_form(key, PluralCategory::Other), "widgets");
}

#[test]
fn rtl_load_json_keeps_current_locale_other_without_isolating_missing_plural_one() {
    static KEYS: [&str; 4] = ["files.one", "files.other", "greeting", "plain.one"];
    static PLURALS: [&str; 1] = ["files"];
    static FORMS: [[u32; 6]; 1] = [[u32::MAX, 0, u32::MAX, u32::MAX, u32::MAX, 1]];
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar_partial", "ar", "Arabic partial", true),
        LocaleInfo::new("ar_missing", "ar", "Arabic missing", true),
    ];
    static EN_TEXT: &str = "1 file{{count}} filesHelloplain";
    static EN_SPANS: [[u8; 8]; 4] = [span(0, 6), span(6, 15), span(21, 5), span(26, 5)];
    static MESSAGES: [Messages; 3] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    // ar_partial defines files.other (omits files.one, greeting, plain.one)
    CATALOG.load_json(1, r#"{"files.other": "ar-files-other"}"#).expect("load ar_partial");
    // ar_missing omits all keys
    CATALOG.load_json(2, r#"{}"#).expect("load ar_missing");

    let files = PluralKey::named(&PLURALS, "files");
    let greeting = Key::named(&KEYS, "greeting");
    let plain_one = Key::named(&KEYS, "plain.one");
    let i18n = I18n::new(&CATALOG);

    assert!(i18n.set_locale(1));
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "ar-files-other");
    assert_eq!(i18n.plural_form(files, PluralCategory::Few), "ar-files-other");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "ar-files-other");
    assert_eq!(i18n.plural(files, 1), "ar-files-other");
    // Untranslated non-plural keys (including non-plural *.one) remain LRI/PDI isolated.
    assert_eq!(i18n.text(greeting), "\u{2066}Hello\u{2069}");
    assert_eq!(i18n.text(plain_one), "\u{2066}plain\u{2069}");

    // When Arabic lacks files.other too, fallback uses isolated English forms.
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "\u{2066}1 file\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::Few), "\u{2066}{{count}} files\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "\u{2066}{{count}} files\u{2069}");
}
