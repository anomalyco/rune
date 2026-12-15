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

fn assert_send_sync<T: Send + Sync>() {}

fn parse_dec(s: &str) -> crate::Decimal {
    s.parse().expect("valid test decimal")
}

#[test]
fn i18n_is_send_sync_and_const_constructible() {
    assert_send_sync::<I18n>();
    static EMPTY: Catalog = Catalog::new(&[], &[], &[], &[], &[]);
    static TRANSLATOR: I18n = I18n::new(&EMPTY);
    assert_eq!(TRANSLATOR.locale_untracked(), 0);
    assert_eq!(TRANSLATOR.locale_revision(), 0);
}

#[test]
fn empty_catalog_signed_decimal_and_invalidation_do_not_panic() {
    static EMPTY: Catalog = Catalog::new(&[], &[], &[], &[], &[]);
    let i18n = I18n::new(&EMPTY);
    let root = Formats::root();
    let d = parse_dec("1.50");

    assert_eq!(i18n.plural_category_i64(-1), root.plural_i64(-1));
    assert_eq!(i18n.plural_category_i64(i64::MIN), root.plural_i64(i64::MIN));
    assert_eq!(i18n.plural_category_decimal(&d), root.plural_decimal(&d));
    assert_eq!(i18n.plural_i64(PluralKey(0), -1), "");
    assert_eq!(i18n.plural_decimal(PluralKey(0), &d), "");
    assert_eq!(i18n.plural_format_i64(PluralKey(0), -1, &[]), "");
    assert_eq!(i18n.plural_format_decimal(PluralKey(0), &d, &[]), "");
    assert_eq!(i18n.format_decimal(&d), root.format_decimal(&d));

    assert_eq!(i18n.locale_revision(), 0);
    assert!(!i18n.set_locale(0));
    assert_eq!(i18n.locale_revision(), 0);
    i18n.invalidate();
    assert_eq!(i18n.locale_revision(), 1);
}

#[test]
fn reactive_reads_invalidate_on_locale_change_for_every_locale_dependent_method() {
    static KEYS: [&str; 3] = ["greeting", "items.one", "items.other"];
    static PLURALS: [&str; 1] = ["items"];
    static FORMS: [[u32; 6]; 1] = [[u32::MAX, 1, u32::MAX, u32::MAX, u32::MAX, 2]];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en-US", "English", false),
        LocaleInfo::new("de", "de-DE", "Deutsch", false),
    ];
    static EN_TEXT: &str = "Hello {{name}}{{count}} item{{count}} items";
    static EN_SPANS: [[u8; 8]; 3] = [span(0, 14), span(14, 14), span(28, 15)];
    static DE_TEXT: &str = "Hallo {{name}}{{count}} Teil{{count}} Teile";
    static DE_SPANS: [[u8; 8]; 3] = [span(0, 14), span(14, 14), span(28, 15)];
    static MESSAGES: [Messages; 2] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::new(DE_TEXT, DE_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    let greeting = Key::named(&KEYS, "greeting");
    let items = PluralKey::named(&PLURALS, "items");
    let d = parse_dec("1.50");

    let cases: [(&str, fn(&I18n, Key, PluralKey, &crate::Decimal)); 19] = [
        ("locale", |i, _, _, _| { assert!(i.locale() < 2); }),
        ("info", |i, _, _, _| { assert!(!i.info().tag().is_empty()); }),
        ("text", |i, g, _, _| { assert!(!i.text(g).is_empty()); }),
        ("format", |i, g, _, _| { assert!(!i.format(g, &[("name", &"Ada")]).is_empty()); }),
        ("plural", |i, _, p, _| { assert!(!i.plural(p, 1).is_empty()); }),
        ("plural_i64", |i, _, p, _| { assert!(!i.plural_i64(p, -1).is_empty()); }),
        ("plural_decimal", |i, _, p, d| { assert!(!i.plural_decimal(p, d).is_empty()); }),
        ("plural_form", |i, _, p, _| { assert!(!i.plural_form(p, PluralCategory::One).is_empty()); }),
        ("plural_format", |i, _, p, _| { assert!(!i.plural_format(p, 1, &[]).is_empty()); }),
        ("plural_format_i64", |i, _, p, _| { assert!(!i.plural_format_i64(p, -1, &[]).is_empty()); }),
        ("plural_format_decimal", |i, _, p, d| { assert!(!i.plural_format_decimal(p, d, &[]).is_empty()); }),
        ("plural_category", |i, _, _, _| { assert_eq!(i.plural_category(1), PluralCategory::One); }),
        ("plural_category_i64", |i, _, _, _| { assert_eq!(i.plural_category_i64(-1), PluralCategory::One); }),
        ("plural_category_decimal", |i, _, _, d| { assert_eq!(i.plural_category_decimal(d), PluralCategory::Other); }),
        ("integer", |i, _, _, _| { assert!(!i.integer(1234).is_empty()); }),
        ("decimal", |i, _, _, _| { assert!(!i.decimal(1.5, 2).is_empty()); }),
        ("format_decimal", |i, _, _, d| { assert!(!i.format_decimal(d).is_empty()); }),
        ("list", |i, _, _, _| { assert!(!i.list(&["a", "b"]).is_empty()); }),
        ("list_or", |i, _, _, _| { assert!(!i.list_or(&["a", "b"]).is_empty()); }),
    ];

    for (name, op) in cases {
        let i18n = I18n::new(&CATALOG);
        let ((), reads) = rune_core::tracked_reads(|| op(&i18n, greeting, items, &d));
        assert!(!reads.changed(), "{name}: unchanged before set_locale");
        assert!(!i18n.set_locale(0), "{name}: same locale is a no-op");
        assert!(!reads.changed(), "{name}: same locale must not invalidate");
        assert!(!i18n.set_locale(99), "{name}: out-of-bounds locale is a no-op");
        assert!(!reads.changed(), "{name}: out-of-bounds locale must not invalidate");
        assert_eq!(i18n.locale_revision(), 0, "{name}: no-op calls must not bump revision");

        assert!(i18n.set_locale(1), "{name}: switching locale returns true");
        assert_eq!(i18n.locale_revision(), 1, "{name}: revision bumps on change");
        assert!(reads.changed(), "{name}: must invalidate on set_locale");
    }
}

#[test]
fn untracked_and_static_queries_do_not_record_reactive_reads() {
    static KEYS: [&str; 1] = ["hello"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [[u8; 8]; 1] = [span(0, 5)];
    static FR_SPANS: [[u8; 8]; 1] = [span(0, 7)];
    static MESSAGES: [Messages; 2] = [
        Messages::new("Hello", EN_SPANS.as_flattened()),
        Messages::new("Bonjour", FR_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    let hello = Key::named(&KEYS, "hello");
    let i18n = I18n::new(&CATALOG);

    let (token, reads) = rune_core::tracked_reads(|| {
        assert_eq!(i18n.catalog().keys().len(), 1);
        assert_eq!(i18n.locales().len(), 2);
        assert_eq!(i18n.locale_untracked(), 0);
        assert_eq!(i18n.locale_revision(), 0);
        assert_eq!(i18n.find_locale("fr"), Some(1));
        assert_eq!(i18n.negotiate(["fr"]), 1);
        assert_eq!(i18n.text_in(0, hello), "Hello");
        i18n.locale_token()
    });

    assert_eq!(token.version(), 0);
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.locale_revision(), 1);
    assert_eq!(token.version(), 1);
    assert!(!reads.changed(), "untracked/static methods must not subscribe to locale changes");

    // Explicit subscription via TrackedToken::record does invalidate.
    let ((), explicit_reads) = rune_core::tracked_reads(|| token.record());
    assert!(!explicit_reads.changed());
    assert!(i18n.set_locale(0));
    assert_eq!(token.version(), 2);
    assert!(explicit_reads.changed());
}

#[test]
fn reactive_derived_cache_set_locale_before_subscribe_and_drop() {
    static KEYS: [&str; 1] = ["greeting"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [[u8; 8]; 1] = [span(0, 14)];
    static FR_SPANS: [[u8; 8]; 1] = [span(0, 16)];
    static MESSAGES: [Messages; 2] = [
        Messages::new("Hello {{name}}", EN_SPANS.as_flattened()),
        Messages::new("Bonjour {{name}}", FR_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    let greeting = Key::named(&KEYS, "greeting");

    let i18n = I18n::new(&CATALOG);
    // Switch before any reactive read initializes the tracked cell.
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.locale_revision(), 1);

    let cache = rune_core::Selector::new();
    let first = cache.get(|| i18n.format(greeting, &[("name", &"Ada")]));
    assert_eq!(&*first, "Bonjour Ada");
    let cached = cache.get(|| panic!("Selector cache must hit while locale is unchanged"));
    assert!(std::rc::Rc::ptr_eq(&first, &cached));

    assert!(i18n.set_locale(0));
    assert_eq!(i18n.locale_revision(), 2);
    let updated = cache.get(|| i18n.format(greeting, &[("name", &"Ada")]));
    assert_eq!(&*updated, "Hello Ada");

    // Dropping a non-static I18n invalidates scopes that read from it.
    let ((), before_drop) = rune_core::tracked_reads(|| {
        assert_eq!(i18n.text(greeting), "Hello {{name}}");
    });
    assert!(!before_drop.changed());
    drop(i18n);
    assert!(before_drop.changed());
}

#[test]
fn invalidate_refreshes_lazy_loaded_locale_and_cross_thread_switch() {
    static KEYS: [&str; 1] = ["greeting"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [[u8; 8]; 1] = [span(0, 5)];
    static MESSAGES: [Messages; 2] = [Messages::new("Hello", EN_SPANS.as_flattened()), Messages::later()];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    static SHARED: I18n = I18n::new(&CATALOG);
    let greeting = Key::named(&KEYS, "greeting");

    assert!(SHARED.set_locale(1));
    let (before_load, reads) = rune_core::tracked_reads(|| SHARED.text(greeting));
    assert_eq!(before_load, "Hello");
    assert!(!reads.changed());

    let rev_before_load = SHARED.locale_revision();
    CATALOG.load_json(1, r#"{"greeting": "Bonjour"}"#).expect("load fr");
    assert!(!SHARED.set_locale(1), "already on locale 1");
    assert_eq!(SHARED.locale_revision(), rev_before_load + 1);
    assert!(reads.changed());

    let rev_before = SHARED.locale_revision();
    SHARED.invalidate();
    assert_eq!(SHARED.locale_revision(), rev_before + 1);
    let (after_load, reads2) = rune_core::tracked_reads(|| SHARED.text(greeting));
    assert_eq!(after_load, "Bonjour");
    assert!(!reads2.changed());

    // A locale switch performed on another thread bumps the atomic revision and immediately
    // invalidates reactive scopes on this thread without needing a follow-up `invalidate`.
    let rev_before_thread = SHARED.locale_revision();
    std::thread::spawn(|| {
        assert!(SHARED.set_locale(0));
    })
    .join()
    .expect("worker thread join");
    assert_eq!(SHARED.locale_untracked(), 0);
    assert_eq!(SHARED.locale_revision(), rev_before_thread + 1);
    assert!(reads2.changed());
    assert_eq!(SHARED.text(greeting), "Hello");
}

#[test]
fn i18n_signed_and_decimal_plurals_select_and_format_across_locales() {
    // Keys (sorted): 0 = temp.few, 1 = temp.many, 2 = temp.one, 3 = temp.other, 4 = temp.two, 5 = temp.zero
    static KEYS: [&str; 6] = ["temp.few", "temp.many", "temp.one", "temp.other", "temp.two", "temp.zero"];
    static PLURALS: [&str; 1] = ["temp"];
    // [Zero, One, Two, Few, Many, Other]
    static FORMS: [[u32; 6]; 1] = [[5, 2, 4, 0, 1, 3]];
    static LOCALES: [LocaleInfo; 4] = [
        LocaleInfo::new("en", "en-US", "English", false),
        LocaleInfo::new("fr", "fr-FR", "Français", false),
        LocaleInfo::new("ru", "ru-RU", "Русский", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
    ];

    static EN_TEXT: &str = "one:{{count}} {{unit}}other:{{count}} {{unit}}";
    static EN_SPANS: [[u8; 8]; 6] = [MISSING, MISSING, span(0, 22), span(22, 24), MISSING, MISSING];

    static FR_TEXT: &str = "fr-many:{{count}}fr-one:{{count}}fr-other:{{count}}";
    static FR_SPANS: [[u8; 8]; 6] = [MISSING, span(0, 17), span(17, 16), span(33, 18), MISSING, MISSING];

    static RU_TEXT: &str = "ru-few:{{count}}ru-many:{{count}}ru-one:{{count}}ru-other:{{count}}";
    static RU_SPANS: [[u8; 8]; 6] = [span(0, 16), span(16, 17), span(33, 16), span(49, 18), MISSING, MISSING];

    static AR_TEXT: &str = "ar-few:{{count}}ar-many:{{count}}ar-one:{{count}}ar-other:{{count}}ar-two:{{count}}ar-zero:{{count}}";
    static AR_SPANS: [[u8; 8]; 6] = [
        span(0, 16),
        span(16, 17),
        span(33, 16),
        span(49, 18),
        span(67, 16),
        span(83, 17),
    ];

    static MESSAGES: [Messages; 4] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::new(FR_TEXT, FR_SPANS.as_flattened()),
        Messages::new(RU_TEXT, RU_SPANS.as_flattened()),
        Messages::new(AR_TEXT, AR_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    let temp = PluralKey::named(&PLURALS, "temp");
    let i18n = I18n::new(&CATALOG);

    let d1 = parse_dec("1");
    let d1_0 = parse_dec("1.0");
    let d1_5 = parse_dec("1.5");
    let d_neg1_0 = parse_dec("-1.0");
    let d_million = parse_dec("1000000");
    let d_million_0 = parse_dec("1000000.0");

    // English: -1 -> One, 1 -> One, 1.0 -> Other, -1.0 -> Other, i64::MIN -> Other
    assert_eq!(i18n.plural_format_i64(temp, -1, &[("unit", &"°C")]), "one:-1 °C");
    assert_eq!(i18n.plural_format_i64(temp, -2, &[("unit", &"°C")]), "other:-2 °C");
    assert_eq!(
        i18n.plural_format_i64(temp, i64::MIN, &[("unit", &"°C")]),
        format!("other:{} °C", i64::MIN)
    );
    // Caller-supplied "count" overrides default Display
    let formatted_min = i18n.integer(-1234);
    assert_eq!(
        i18n.plural_format_i64(temp, -1234, &[("count", &formatted_min), ("unit", &"°C")]),
        "other:-1,234 °C"
    );
    assert_eq!(i18n.plural_format_decimal(temp, &d1, &[("unit", &"°C")]), "one:1 °C");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_0, &[("unit", &"°C")]), "other:1.0 °C");
    assert_eq!(i18n.plural_format_decimal(temp, &d_neg1_0, &[("unit", &"°C")]), "other:-1.0 °C");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_5, &[("unit", &"°C")]), "other:1.5 °C");

    // French: 1, 1.0, 1.5 -> One; 1_000_000 -> Many; 1_000_000.0 -> Other
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.plural_format_i64(temp, -1, &[]), "fr-one:-1");
    assert_eq!(i18n.plural_format_decimal(temp, &d1, &[]), "fr-one:1");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_0, &[]), "fr-one:1.0");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_5, &[]), "fr-one:1.5");
    assert_eq!(i18n.plural_format_decimal(temp, &d_million, &[]), "fr-many:1000000");
    assert_eq!(i18n.plural_format_decimal(temp, &d_million_0, &[]), "fr-other:1000000.0");
    let fr_d1_5 = i18n.format_decimal(&d1_5);
    assert_eq!(fr_d1_5, "1,5");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_5, &[("count", &fr_d1_5)]), "fr-one:1,5");

    // Russian: -1 -> One, -2 -> Few, i64::MIN -> Many, 1.0 -> Other, 1.5 -> Other
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.plural_format_i64(temp, -1, &[]), "ru-one:-1");
    assert_eq!(i18n.plural_format_i64(temp, -2, &[]), "ru-few:-2");
    assert_eq!(i18n.plural_format_i64(temp, i64::MIN, &[]), format!("ru-many:{}", i64::MIN));
    assert_eq!(i18n.plural_format_decimal(temp, &d1, &[]), "ru-one:1");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_0, &[]), "ru-other:1.0");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_5, &[]), "ru-other:1.5");

    // Arabic: 0 -> Zero, 1 and 1.0 -> One, 1.5 -> Other, -2 -> Two, i64::MIN -> Few
    assert!(i18n.set_locale(3));
    assert_eq!(i18n.plural_format_i64(temp, 0, &[]), "ar-zero:0");
    assert_eq!(i18n.plural_format_i64(temp, -2, &[]), "ar-two:-2");
    assert_eq!(i18n.plural_format_i64(temp, i64::MIN, &[]), format!("ar-few:{}", i64::MIN));
    assert_eq!(i18n.plural_format_decimal(temp, &d1, &[]), "ar-one:1");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_0, &[]), "ar-one:1.0");
    assert_eq!(i18n.plural_format_decimal(temp, &d1_5, &[]), "ar-other:1.5");
}

#[test]
fn bcp47_parent_chain_resolves_multi_step_and_regional_fallbacks() {
    // Keys (sorted): 0 = base, 1 = hk, 2 = parent, 3 = script
    static KEYS: [&str; 4] = ["base", "hk", "parent", "script"];
    static LOCALES: [LocaleInfo; 8] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("zh", "zh", "中文", false),
        LocaleInfo::new("zh_hant", "ZH_hant", "繁體中文", false),
        LocaleInfo::new("zh_hant_hk", "zh-Hant-HK", "繁體中文（香港）", false),
        LocaleInfo::new("fr", "fr", "Français", false),
        LocaleInfo::new("fr_ca", "fr-CA", "Français (Canada)", false),
        LocaleInfo::new("pt", "pt", "Português", false),
        LocaleInfo::new("pt_br", "pt-BR", "Português (Brasil)", false),
    ];

    static EN_TEXT: &str = "en-baseen-hken-parenten-script";
    static EN_SPANS: [[u8; 8]; 4] = [span(0, 7), span(7, 5), span(12, 9), span(21, 9)];

    // zh translates parent + script + hk (misses base -> en)
    static ZH_TEXT: &str = "zh-hkzh-parentzh-script";
    static ZH_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 5), span(5, 9), span(14, 9)];

    // zh-Hant overrides script + hk (inherits parent from zh, base from en)
    static ZHT_TEXT: &str = "zht-hkzht-script";
    static ZHT_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 6), MISSING, span(6, 10)];

    // zh-Hant-HK overrides hk only (inherits script from zh-Hant, parent from zh, base from en)
    static ZHT_HK_TEXT: &str = "hk-only";
    static ZHT_HK_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 7), MISSING, MISSING];

    // fr translates parent + hk (misses base -> en)
    static FR_TEXT: &str = "fr-hkfr-parent";
    static FR_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 5), span(5, 9), MISSING];

    // fr-CA overrides hk only (inherits parent from fr, base from en)
    static FR_CA_TEXT: &str = "fr-ca-hk";
    static FR_CA_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 8), MISSING, MISSING];

    // pt translates parent (misses base -> en)
    static PT_TEXT: &str = "pt-parent";
    static PT_SPANS: [[u8; 8]; 4] = [MISSING, MISSING, span(0, 9), MISSING];

    // pt-BR overrides hk only (inherits parent from pt, base from en)
    static PT_BR_TEXT: &str = "pt-br-hk";
    static PT_BR_SPANS: [[u8; 8]; 4] = [MISSING, span(0, 8), MISSING, MISSING];

    static MESSAGES: [Messages; 8] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::new(ZH_TEXT, ZH_SPANS.as_flattened()),
        Messages::new(ZHT_TEXT, ZHT_SPANS.as_flattened()),
        Messages::new(ZHT_HK_TEXT, ZHT_HK_SPANS.as_flattened()),
        Messages::new(FR_TEXT, FR_SPANS.as_flattened()),
        Messages::new(FR_CA_TEXT, FR_CA_SPANS.as_flattened()),
        Messages::new(PT_TEXT, PT_SPANS.as_flattened()),
        Messages::new(PT_BR_TEXT, PT_BR_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);

    let base = Key::named(&KEYS, "base");
    let hk = Key::named(&KEYS, "hk");
    let parent = Key::named(&KEYS, "parent");
    let script = Key::named(&KEYS, "script");
    let i18n = I18n::new(&CATALOG);

    // 4-step chain: zh-Hant-HK -> zh-Hant -> zh -> en
    assert!(i18n.set_locale(3));
    assert_eq!(i18n.text(hk), "hk-only");
    assert_eq!(i18n.text(script), "zht-script");
    assert_eq!(i18n.text(parent), "zh-parent");
    assert_eq!(i18n.text(base), "en-base");

    // fr-CA -> fr -> en
    assert!(i18n.set_locale(5));
    assert_eq!(i18n.text(hk), "fr-ca-hk");
    assert_eq!(i18n.text(parent), "fr-parent");
    assert_eq!(i18n.text(base), "en-base");

    // pt-BR -> pt -> en
    assert!(i18n.set_locale(7));
    assert_eq!(i18n.text(hk), "pt-br-hk");
    assert_eq!(i18n.text(parent), "pt-parent");
    assert_eq!(i18n.text(base), "en-base");

    // Out-of-bounds locale index falls back cleanly to source 0.
    assert_eq!(i18n.text_in(99, base), "en-base");
}

#[test]
fn bcp47_parent_chain_plurals_preserve_local_other_before_parent_category() {
    // Keys (sorted): 0 = files.many, 1 = files.one, 2 = files.other
    static KEYS: [&str; 3] = ["files.many", "files.one", "files.other"];
    static PLURALS: [&str; 1] = ["files"];
    // [Zero, One, Two, Few, Many, Other]
    static FORMS: [[u32; 6]; 1] = [[u32::MAX, 1, u32::MAX, u32::MAX, 0, 2]];
    static LOCALES: [LocaleInfo; 6] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
        LocaleInfo::new("fr_ca_other", "fr-CA", "Français (Canada, other only)", false),
        LocaleInfo::new("fr_ca_many", "fr-CA", "Français (Canada, many only)", false),
        LocaleInfo::new("fr_ca_empty", "fr-CA", "Français (Canada, empty)", false),
        LocaleInfo::new("pt_br_empty", "pt-BR", "Português (Brasil, no pt parent)", false),
    ];

    static EN_TEXT: &str = "1 file{{count}} files";
    static EN_SPANS: [[u8; 8]; 3] = [MISSING, span(0, 6), span(6, 15)];

    // fr defines one + many + other
    static FR_TEXT: &str = "fr-manyfr-onefr-other";
    static FR_SPANS: [[u8; 8]; 3] = [span(0, 7), span(7, 6), span(13, 8)];

    // fr_ca_other defines ONLY other (omits one and many): (fr-CA, Other) must beat (fr, One)/(fr, Many)
    static FR_CA_OTHER_TEXT: &str = "fr-ca-other";
    static FR_CA_OTHER_SPANS: [[u8; 8]; 3] = [MISSING, MISSING, span(0, 11)];

    // fr_ca_many defines ONLY many (omits one and other): Many -> fr-CA; One -> fr-one; Few -> fr-other
    static FR_CA_MANY_TEXT: &str = "fr-ca-many";
    static FR_CA_MANY_SPANS: [[u8; 8]; 3] = [span(0, 10), MISSING, MISSING];

    static EMPTY_SPANS: [[u8; 8]; 3] = [MISSING, MISSING, MISSING];

    static MESSAGES: [Messages; 6] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::new(FR_TEXT, FR_SPANS.as_flattened()),
        Messages::new(FR_CA_OTHER_TEXT, FR_CA_OTHER_SPANS.as_flattened()),
        Messages::new(FR_CA_MANY_TEXT, FR_CA_MANY_SPANS.as_flattened()),
        Messages::new("", EMPTY_SPANS.as_flattened()),
        Messages::new("", EMPTY_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);
    let files = PluralKey::named(&PLURALS, "files");
    let i18n = I18n::new(&CATALOG);

    // fr_ca_other: (fr-CA, Other) beats (fr, One) and (fr, Many)
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "fr-ca-other");
    assert_eq!(i18n.plural_form(files, PluralCategory::Many), "fr-ca-other");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "fr-ca-other");

    // fr_ca_many: Many -> fr-CA; One -> fr-one; Few/Other -> fr-other
    assert!(i18n.set_locale(3));
    assert_eq!(i18n.plural_form(files, PluralCategory::Many), "fr-ca-many");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "fr-one");
    assert_eq!(i18n.plural_form(files, PluralCategory::Few), "fr-other");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "fr-other");

    // fr_ca_empty: inherits every form from fr before en
    assert!(i18n.set_locale(4));
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "fr-one");
    assert_eq!(i18n.plural_form(files, PluralCategory::Many), "fr-many");
    assert_eq!(i18n.plural_form(files, PluralCategory::Few), "fr-other");
    assert_eq!(i18n.plural(files, 1), "fr-one");
    assert_eq!(i18n.plural(files, 1_000_000), "fr-many");
    assert_eq!(i18n.plural(files, 5), "fr-other");

    // pt_br_empty (no pt parent in catalog): falls back to en
    assert!(i18n.set_locale(5));
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "1 file");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "{{count}} files");
}

#[test]
fn rtl_load_json_inherits_rtl_parent_without_isolation_and_isolates_ltr_fallback() {
    // Keys (sorted):
    // 0 = docs.one, 1 = docs.other, 2 = farewell, 3 = files.one, 4 = files.other, 5 = greeting, 6 = local
    static KEYS: [&str; 7] = [
        "docs.one",
        "docs.other",
        "farewell",
        "files.one",
        "files.other",
        "greeting",
        "local",
    ];
    static PLURALS: [&str; 2] = ["docs", "files"];
    // [Zero, One, Two, Few, Many, Other]
    static FORMS: [[u32; 6]; 2] = [
        [u32::MAX, 0, u32::MAX, u32::MAX, u32::MAX, 1],
        [u32::MAX, 3, u32::MAX, u32::MAX, u32::MAX, 4],
    ];
    static LOCALES: [LocaleInfo; 6] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
        LocaleInfo::new("pa", "pa", "ਪੰਜਾਬੀ", false),
        LocaleInfo::new("pa_arab", "pa-Arab", "پنجابی", true),
        LocaleInfo::new("pa_arab_pk", "pa-Arab-PK", "پنجابی (پاکستان)", true),
    ];

    static EN_TEXT: &str = "1 doc{{count}} docsGoodbye1 file{{count}} filesHelloLocal";
    static EN_SPANS: [[u8; 8]; 7] = [
        span(0, 5),   // docs.one = "1 doc"
        span(5, 14),  // docs.other = "{{count}} docs"
        span(19, 7),  // farewell = "Goodbye"
        span(26, 6),  // files.one = "1 file"
        span(32, 15), // files.other = "{{count}} files"
        span(47, 5),  // greeting = "Hello"
        span(52, 5),  // local = "Local"
    ];
    static MESSAGES: [Messages; 6] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    // ar defines greeting, files.other (omits files.one), docs.one (omits docs.other), omits farewell
    CATALOG
        .load_json(1, r#"{"greeting": "مرحبا", "files.other": "ملفات", "docs.one": "مستند واحد"}"#)
        .expect("load ar");
    // ar-EG overrides local only; inherits greeting/files/docs from ar and farewell from en
    CATALOG.load_json(2, r#"{"local": "محلي"}"#).expect("load ar-EG");

    // Mixed-direction chain: pa (LTR) defines greeting, pa-Arab (RTL) defines local only,
    // pa-Arab-PK (RTL) defines nothing.
    CATALOG.load_json(3, r#"{"greeting": "pa-hello", "files.other": "pa-files"}"#).expect("load pa");
    CATALOG.load_json(4, r#"{"local": "pa-arab-local"}"#).expect("load pa-Arab");
    CATALOG.load_json(5, r#"{}"#).expect("load pa-Arab-PK");

    let greeting = Key::named(&KEYS, "greeting");
    let farewell = Key::named(&KEYS, "farewell");
    let local = Key::named(&KEYS, "local");
    let files = PluralKey::named(&PLURALS, "files");
    let docs = PluralKey::named(&PLURALS, "docs");
    let i18n = I18n::new(&CATALOG);

    // ar-EG (RTL -> RTL parent ar): NO spurious LRI/PDI wrapping for ar-provided keys!
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.text(local), "محلي");
    assert_eq!(i18n.text(greeting), "مرحبا");
    // Missing from both ar-EG and ar -> falls back to LTR source en WITH LRI/PDI wrapping.
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
    // Plurals: ar defines files.other (omits files.one) -> ar-EG inherits "ملفات" cleanly.
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "ملفات");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "ملفات");
    // Plurals: ar defines docs.one (omits docs.other) -> One inherits "مستند واحد", Other isolates en.
    assert_eq!(i18n.plural_form(docs, PluralCategory::One), "مستند واحد");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Other), "\u{2066}{{count}} docs\u{2069}");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Few), "\u{2066}{{count}} docs\u{2069}");

    // Mixed-direction chain: pa-Arab-PK (RTL) -> pa-Arab (RTL) -> pa (LTR) -> en (LTR)
    assert!(i18n.set_locale(5));
    // Inherited from RTL parent pa-Arab: NO LRI/PDI
    assert_eq!(i18n.text(local), "pa-arab-local");
    // Inherited from LTR parent pa: LRI/PDI around pa's text (NOT en's!)
    assert_eq!(i18n.text(greeting), "\u{2066}pa-hello\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "\u{2066}pa-files\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "\u{2066}pa-files\u{2069}");
    // Missing from pa-Arab-PK, pa-Arab, and pa -> isolates LTR source en
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
}

#[test]
fn rtl_source_locale_never_injects_ltr_isolation_into_rtl_child() {
    static KEYS: [&str; 2] = ["greeting", "local"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
    ];
    static AR_TEXT: &str = "مرحباأساسي";
    static AR_SPANS: [[u8; 8]; 2] = [span(0, "مرحبا".len() as u32), span("مرحبا".len() as u32, "أساسي".len() as u32)];
    static MESSAGES: [Messages; 2] = [Messages::new(AR_TEXT, AR_SPANS.as_flattened()), Messages::later()];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);

    CATALOG.load_json(1, r#"{"local": "مصري"}"#).expect("load ar-EG");
    let greeting = Key::named(&KEYS, "greeting");
    let local = Key::named(&KEYS, "local");
    let i18n = I18n::new(&CATALOG);
    assert!(i18n.set_locale(1));
    assert_eq!(i18n.text(local), "مصري");
    assert_eq!(i18n.text(greeting), "مرحبا");
}

#[test]
fn rtl_load_json_is_order_independent_for_child_before_parent_and_mixed_direction_chains() {
    // Keys (sorted):
    // 0 = docs.one, 1 = docs.other, 2 = farewell, 3 = files.one, 4 = files.other, 5 = local, 6 = save
    static KEYS: [&str; 7] = [
        "docs.one",
        "docs.other",
        "farewell",
        "files.one",
        "files.other",
        "local",
        "save",
    ];
    static PLURALS: [&str; 2] = ["docs", "files"];
    // [Zero, One, Two, Few, Many, Other]
    static FORMS: [[u32; 6]; 2] = [
        [u32::MAX, 0, u32::MAX, u32::MAX, u32::MAX, 1],
        [u32::MAX, 3, u32::MAX, u32::MAX, u32::MAX, 4],
    ];
    static LOCALES: [LocaleInfo; 7] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
        LocaleInfo::new("pa", "pa", "ਪੰਜਾਬੀ", false),
        LocaleInfo::new("pa_arab", "pa-Arab", "پنجابی", true),
        LocaleInfo::new("pa_arab_pk", "pa-Arab-PK", "پنجابی (پاکستان)", true),
        LocaleInfo::new("ar_blob", "ar-SA", "العربية (السعودية)", true),
    ];

    static EN_TEXT: &str = "1 doc{{count}} docsGoodbye1 file{{count}} filesLocalSave";
    static EN_SPANS: [[u8; 8]; 7] = [
        span(0, 5),   // docs.one = "1 doc"
        span(5, 14),  // docs.other = "{{count}} docs"
        span(19, 7),  // farewell = "Goodbye"
        span(26, 6),  // files.one = "1 file"
        span(32, 15), // files.other = "{{count}} files"
        span(47, 5),  // local = "Local"
        span(52, 4),  // save = "Save"
    ];
    const BLOB_TEXT: &str = "\u{2066}Save\u{2069}";
    static BLOB_SPANS: [[u8; 8]; 7] = [
        MISSING,
        MISSING,
        MISSING,
        MISSING,
        MISSING,
        MISSING,
        span(0, BLOB_TEXT.len() as u32),
    ];
    static MESSAGES: [Messages; 7] = [
        Messages::new(EN_TEXT, EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &PLURALS, &FORMS, &LOCALES, &MESSAGES);

    let farewell = Key::named(&KEYS, "farewell");
    let local = Key::named(&KEYS, "local");
    let save = Key::named(&KEYS, "save");
    let docs = PluralKey::named(&PLURALS, "docs");
    let files = PluralKey::named(&PLURALS, "files");
    let i18n = I18n::new(&CATALOG);

    // Reverse order: load RTL child ar-EG BEFORE its RTL parent ar.
    CATALOG.load_json(2, r#"{"local": "محلي"}"#).expect("load ar-EG first");
    assert!(i18n.set_locale(2));
    assert_eq!(i18n.text(local), "محلي");
    assert_eq!(i18n.text(save), "\u{2066}Save\u{2069}");
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "\u{2066}1 file\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "\u{2066}{{count}} files\u{2069}");
    assert_eq!(i18n.plural_form(docs, PluralCategory::One), "\u{2066}1 doc\u{2069}");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Other), "\u{2066}{{count}} docs\u{2069}");
    assert_eq!(i18n.text_in(0, save), "Save");

    // Once RTL parent ar loads, ar-EG must inherit ar immediately with no stale LRI/PDI shadow.
    CATALOG
        .load_json(1, r#"{"save": "حفظ", "files.other": "ملفات", "docs.one": "مستند واحد"}"#)
        .expect("load ar second");
    assert_eq!(i18n.text(local), "محلي");
    assert_eq!(i18n.text(save), "حفظ");
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "ملفات");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "ملفات");
    assert_eq!(i18n.plural_form(docs, PluralCategory::One), "مستند واحد");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Other), "\u{2066}{{count}} docs\u{2069}");
    assert_eq!(i18n.plural_form(docs, PluralCategory::Few), "\u{2066}{{count}} docs\u{2069}");

    // Bottom-up mixed-direction chain: pa-Arab-PK (RTL) -> pa-Arab (RTL) -> pa (LTR) -> en (LTR).
    CATALOG.load_json(5, r#"{}"#).expect("load pa-Arab-PK first");
    assert!(i18n.set_locale(5));
    assert_eq!(i18n.text(local), "\u{2066}Local\u{2069}");
    assert_eq!(i18n.text(save), "\u{2066}Save\u{2069}");

    CATALOG.load_json(4, r#"{"local": "pa-arab-local"}"#).expect("load pa-Arab second");
    assert_eq!(i18n.text(local), "pa-arab-local");
    assert_eq!(i18n.text(save), "\u{2066}Save\u{2069}");

    CATALOG.load_json(3, r#"{"save": "pa-save", "files.other": "pa-files"}"#).expect("load pa last");
    assert_eq!(i18n.text(local), "pa-arab-local");
    assert_eq!(i18n.text(save), "\u{2066}pa-save\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::One), "\u{2066}pa-files\u{2069}");
    assert_eq!(i18n.plural_form(files, PluralCategory::Other), "\u{2066}pa-files\u{2069}");
    assert_eq!(i18n.text(farewell), "\u{2066}Goodbye\u{2069}");
    assert_eq!(i18n.text_in(3, save), "pa-save");

    // Build-time RTL blob with pre-baked LRI/PDI is never double-wrapped.
    CATALOG.load_blob(6, BLOB_TEXT, BLOB_SPANS.as_flattened()).expect("load ar_blob");
    assert_eq!(i18n.text_in(6, save), "\u{2066}Save\u{2069}");
}
