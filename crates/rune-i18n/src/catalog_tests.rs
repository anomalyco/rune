use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use super::{Catalog, FallbackChain, Key, LocaleInfo, Messages, PluralKey, fallback_parents, normalize_tag};
use crate::{I18n, PackedKeys, PluralCategory};

const fn span(start: u32, len: u32) -> [u8; 8] {
    let s = start.to_le_bytes();
    let l = len.to_le_bytes();
    [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
}

struct DropFlag {
    dropped: Arc<AtomicBool>,
    disarmed: bool,
}

impl DropFlag {
    fn new(dropped: Arc<AtomicBool>) -> Self {
        Self { dropped, disarmed: false }
    }

    fn disarm(mut self) {
        self.disarmed = true;
    }
}

impl Drop for DropFlag {
    fn drop(&mut self) {
        if !self.disarmed {
            self.dropped.store(true, Ordering::Release);
        }
    }
}

#[test]
fn get_returns_none_when_key_index_overflows_span_offset() {
    let messages = Messages::new("hi", &[0, 0, 0, 0, 2, 0, 0, 0]);
    assert_eq!(messages.get(0), Some("hi"));
    assert_eq!(messages.get(1), None);
    assert_eq!(messages.get(usize::MAX / 8), None);
    assert_eq!(messages.get(usize::MAX / 8 + 1), None);
    assert_eq!(messages.get(usize::MAX / 4), None);
    assert_eq!(messages.get(usize::MAX), None);
}

#[test]
fn get_returns_none_when_span_end_overflows_u32() {
    const fn entry(start: u32, len: u32) -> [u8; 8] {
        let s = start.to_le_bytes();
        let l = len.to_le_bytes();
        [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
    }
    static SPANS: [[u8; 8]; 7] = [
        entry(0, 2),
        entry(1, u32::MAX),
        entry(u32::MAX - 1, 2),
        entry(u32::MAX - 1, 3),
        entry(0x8000_0000, 0x8000_0000),
        entry(u32::MAX, 1),
        entry(1, u32::MAX - 1),
    ];
    let messages = Messages::new("hi", SPANS.as_flattened());
    assert_eq!(messages.get(0), Some("hi"));
    assert_eq!(messages.get(1), None);
    assert_eq!(messages.get(2), None);
    assert_eq!(messages.get(3), None);
    assert_eq!(messages.get(4), None);
    assert_eq!(messages.get(5), None);
    assert_eq!(messages.get(6), None);
}

#[test]
fn a_locale_left_for_run_time_takes_its_blob_once_and_refuses_another_builds() {
    static LOCALES: [LocaleInfo; 2] = [LocaleInfo::new("en", "en", "English", false), LocaleInfo::new("de", "de", "Deutsch", false)];
    static MESSAGES: [Messages; 2] = [Messages::new("hi", &[0, 0, 0, 0, 2, 0, 0, 0]), Messages::later()];
    static CATALOG: Catalog = Catalog::new(&["greeting"], &[], &[], &LOCALES, &MESSAGES);
    let key = Key::named(CATALOG.keys(), "greeting");

    assert!(!CATALOG.present(1));
    assert!(CATALOG.load_blob(1, "hallo", &[0, 0, 0, 0, 5]).is_err());
    assert!(!CATALOG.present(1));
    assert_eq!(CATALOG.load_blob(1, "hallo", &[0, 0, 0, 0, 5, 0, 0, 0]), Ok(()));
    assert_eq!(MESSAGES[1].get(key.index()), Some("hallo"));
    // Here already: a second blob changes nothing.
    assert_eq!(CATALOG.load_blob(1, "moin", &[0, 0, 0, 0, 4, 0, 0, 0]), Ok(()));
    assert_eq!(MESSAGES[1].get(key.index()), Some("hallo"));
    assert!(CATALOG.load_blob(2, "", &[]).is_err());
}

#[test]
fn publish_with_drops_losing_concurrent_initializer_before_returning() {
    static WINNER_SPANS: [u8; 8] = span(0, 6);
    static LOSER_SPANS: [u8; 8] = span(0, 5);
    static EMBEDDED_SPANS: [u8; 8] = span(0, 8);

    let messages = Messages::later();
    let winner_entered = Barrier::new(2);
    let loser_ready = Barrier::new(2);
    let release_winner = Barrier::new(2);
    let init_calls = AtomicUsize::new(0);
    let winner_dropped = Arc::new(AtomicBool::new(false));
    let loser_dropped = Arc::new(AtomicBool::new(false));

    let (winner_won, loser_won) = std::thread::scope(|scope| {
        let winner_flag = DropFlag::new(Arc::clone(&winner_dropped));
        let winner = scope.spawn(|| {
            messages.publish_with(|| {
                winner_entered.wait();
                release_winner.wait();
                init_calls.fetch_add(1, Ordering::AcqRel);
                winner_flag.disarm();
                ("winner", WINNER_SPANS.as_slice())
            })
        });

        winner_entered.wait();

        let loser_flag = DropFlag::new(Arc::clone(&loser_dropped));
        let loser = scope.spawn(|| {
            loser_ready.wait();
            let won = messages.publish_with(|| {
                init_calls.fetch_add(1, Ordering::AcqRel);
                loser_flag.disarm();
                ("loser", LOSER_SPANS.as_slice())
            });
            assert!(!won);
            assert!(loser_dropped.load(Ordering::Acquire));
            won
        });

        loser_ready.wait();
        for _ in 0..8 {
            std::thread::yield_now();
        }
        release_winner.wait();

        (winner.join().unwrap(), loser.join().unwrap())
    });

    assert!(winner_won);
    assert!(!loser_won);
    assert_eq!(init_calls.load(Ordering::Acquire), 1);
    assert!(!winner_dropped.load(Ordering::Acquire));
    assert!(loser_dropped.load(Ordering::Acquire));
    assert_eq!(messages.get(0), Some("winner"));

    // Subsequent owned publication on an already-loaded or embedded locale drops without leaking.
    assert!(!messages.publish_owned(
        "second".to_owned().into_boxed_str(),
        span(0, 6).to_vec().into_boxed_slice(),
    ));
    assert_eq!(messages.get(0), Some("winner"));

    let embedded = Messages::new("built-in", &EMBEDDED_SPANS);
    let embedded_dropped = Arc::new(AtomicBool::new(false));
    let embedded_flag = DropFlag::new(Arc::clone(&embedded_dropped));
    assert!(!embedded.publish_with(|| {
        embedded_flag.disarm();
        ("ignored", WINNER_SPANS.as_slice())
    }));
    assert!(embedded_dropped.load(Ordering::Acquire));
    assert!(!embedded.publish_owned(
        "ignored".to_owned().into_boxed_str(),
        span(0, 7).to_vec().into_boxed_slice(),
    ));
    assert_eq!(embedded.get(0), Some("built-in"));
}

#[test]
fn publish_with_many_concurrent_callers_invokes_exactly_one_initializer() {
    const THREADS: usize = 8;
    static LABELS: [&str; THREADS] = ["t0", "t1", "t2", "t3", "t4", "t5", "t6", "t7"];
    static LABEL_SPANS: [u8; 8] = span(0, 2);

    let messages = Messages::later();
    let start = Barrier::new(THREADS);
    let init_calls = AtomicUsize::new(0);
    let drop_flags: Vec<Arc<AtomicBool>> = (0..THREADS).map(|_| Arc::new(AtomicBool::new(false))).collect();

    let outcomes: Vec<bool> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|idx| {
                let flag_state = Arc::clone(&drop_flags[idx]);
                let label = LABELS[idx];
                let start = &start;
                let messages = &messages;
                let init_calls = &init_calls;
                scope.spawn(move || {
                    let flag = DropFlag::new(Arc::clone(&flag_state));
                    start.wait();
                    let won = messages.publish_with(|| {
                        init_calls.fetch_add(1, Ordering::AcqRel);
                        flag.disarm();
                        (label, LABEL_SPANS.as_slice())
                    });
                    assert_eq!(flag_state.load(Ordering::Acquire), !won);
                    won
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(outcomes.iter().filter(|&&won| won).count(), 1);
    assert_eq!(init_calls.load(Ordering::Acquire), 1);
    assert_eq!(drop_flags.iter().filter(|f| f.load(Ordering::Acquire)).count(), THREADS - 1);
    let winner_idx = outcomes.iter().position(|&won| won).unwrap();
    assert_eq!(messages.get(0), Some(LABELS[winner_idx]));
}

#[test]
fn load_json_concurrent_first_load_preserves_single_winner_and_lifetime() {
    const THREADS: usize = 8;
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [u8; 8] = span(0, 2);
    static LATER_BLOB_SPANS: [u8; 8] = span(0, 6);
    static MESSAGES: [Messages; 2] = [Messages::new("hi", &EN_SPANS), Messages::later()];
    static CATALOG: Catalog = Catalog::new(&["greeting"], &[], &[], &LOCALES, &MESSAGES);

    let key = Key::named(CATALOG.keys(), "greeting");
    let payloads: Vec<String> = (0..THREADS).map(|i| format!(r#"{{"greeting": "bonjour-{i}"}}"#)).collect();
    let start = Barrier::new(THREADS);

    let observed: Vec<&'static str> = std::thread::scope(|scope| {
        let handles: Vec<_> = payloads
            .iter()
            .map(|payload| {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    assert_eq!(CATALOG.load_json(1, payload), Ok(()));
                    MESSAGES[1].get(key.index()).unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert!(CATALOG.present(1));
    let winner = observed[0];
    assert!(winner.starts_with("bonjour-"));
    for seen in &observed {
        assert_eq!(*seen, winner);
        assert_eq!(seen.as_ptr(), winner.as_ptr());
    }

    // Later loads (valid, invalid, or blob) leave the published table and its address untouched.
    assert_eq!(CATALOG.load_json(1, r#"{"greeting": "salut"}"#), Ok(()));
    assert_eq!(CATALOG.load_json(1, "{not valid json"), Ok(()));
    assert_eq!(CATALOG.load_blob(1, "coucou", &LATER_BLOB_SPANS), Ok(()));
    let after = MESSAGES[1].get(key.index()).unwrap();
    assert_eq!(after, winner);
    assert_eq!(after.as_ptr(), winner.as_ptr());
}

#[test]
fn load_json_retries_after_parse_error_and_preserves_embedded_or_blob_locales() {
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("es", "es", "Español", false),
        LocaleInfo::new("de", "de", "Deutsch", false),
    ];
    static EN_SPANS: [u8; 8] = span(0, 2);
    static DE_SPANS: [u8; 8] = span(0, 5);
    static MESSAGES: [Messages; 3] = [
        Messages::new("hi", &EN_SPANS),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&["greeting"], &[], &[], &LOCALES, &MESSAGES);

    assert!(CATALOG.load_json(3, r#"{"greeting": "out"}"#).is_err());

    // Invalid JSON and non-object JSON fail without marking the locale present.
    assert!(!CATALOG.present(1));
    assert!(CATALOG.load_json(1, "{not json").is_err());
    assert!(!CATALOG.present(1));
    assert!(CATALOG.load_json(1, r#"["not", "an", "object"]"#).is_err());
    assert!(!CATALOG.present(1));

    // A later valid load succeeds and installs the table once.
    assert_eq!(CATALOG.load_json(1, r#"{"greeting": "hola"}"#), Ok(()));
    assert!(CATALOG.present(1));
    let es = MESSAGES[1].get(0).unwrap();
    assert_eq!(es, "hola");
    assert_eq!(CATALOG.load_json(1, r#"{"greeting": "buenas"}"#), Ok(()));
    let es_after = MESSAGES[1].get(0).unwrap();
    assert_eq!(es_after, "hola");
    assert_eq!(es_after.as_ptr(), es.as_ptr());

    // Embedded locale ignores load_json and keeps its static slice address.
    let en = MESSAGES[0].get(0).unwrap();
    assert_eq!(CATALOG.load_json(0, r#"{"greeting": "hey"}"#), Ok(()));
    let en_after = MESSAGES[0].get(0).unwrap();
    assert_eq!(en_after, "hi");
    assert_eq!(en_after.as_ptr(), en.as_ptr());

    // A locale loaded via load_blob ignores subsequent load_json calls.
    assert_eq!(CATALOG.load_blob(2, "hallo", &DE_SPANS), Ok(()));
    let de = MESSAGES[2].get(0).unwrap();
    assert_eq!(CATALOG.load_json(2, r#"{"greeting": "servus"}"#), Ok(()));
    let de_after = MESSAGES[2].get(0).unwrap();
    assert_eq!(de_after, "hallo");
    assert_eq!(de_after.as_ptr(), de.as_ptr());
}

#[test]
fn fallback_parents_builds_bcp47_chains_case_and_separator_insensitively() {
    assert_eq!(normalize_tag("  ZH_Hant-HK  "), "zh-hant-hk");
    assert_eq!(normalize_tag("de_DE_u_co_phonebk"), "de-de-u-co-phonebk");

    // Multi-step chain + regional locales + child listed before parent + mixed case/underscores
    let tags = [
        "en",                 // 0: source
        "zh-Hant-HK",         // 1 -> 2 -> 3 -> 0
        "ZH_hant",            // 2 -> 3 -> 0
        "zh",                 // 3 -> 0
        "fr",                 // 4 -> 0
        "FR_ca",              // 5 -> 4 -> 0
        "pt",                 // 6 -> 0
        "pt-BR",              // 7 -> 6 -> 0
        "ar",                 // 8 -> 0
        "ar-EG",              // 9 -> 8 -> 0
        "de",                 // 10 -> 0
        "de-DE",              // 11 -> 10 -> 0
        "de-DE-u-co-phonebk", // 12 -> 11 -> 10 -> 0 (strips singleton -u-)
        "en-x-custom",        // 13 -> 0 (strips singleton -x-)
        "x-private",          // 14 -> 0 (singleton only -> source)
    ];
    let parents = fallback_parents(tags);
    let chain = |idx: usize| FallbackChain::new(&parents, idx).collect::<Vec<_>>();

    assert_eq!(chain(0), vec![0]);
    assert_eq!(chain(1), vec![1, 2, 3, 0]);
    assert_eq!(chain(2), vec![2, 3, 0]);
    assert_eq!(chain(3), vec![3, 0]);
    assert_eq!(chain(5), vec![5, 4, 0]);
    assert_eq!(chain(7), vec![7, 6, 0]);
    assert_eq!(chain(9), vec![9, 8, 0]);
    assert_eq!(chain(12), vec![12, 11, 10, 0]);
    assert_eq!(chain(13), vec![13, 0]);
    assert_eq!(chain(14), vec![14, 0]);

    // Skipped intermediate tag: zh-Hant-HK -> zh -> en when zh-Hant is absent
    let skipped = fallback_parents(["en", "zh", "zh-Hant-HK"]);
    assert_eq!(FallbackChain::new(&skipped, 2).collect::<Vec<_>>(), vec![2, 1, 0]);
}

#[test]
fn fallback_parents_is_acyclic_for_regional_source_duplicates_and_empty_catalog() {
    // Source locale 0 is regional ("en-US") while "en" is at index 1: must NOT cycle 0 <-> 1.
    let regional_source = fallback_parents(["en-US", "en", "en-GB"]);
    assert_eq!(FallbackChain::new(&regional_source, 0).collect::<Vec<_>>(), vec![0]);
    assert_eq!(FallbackChain::new(&regional_source, 1).collect::<Vec<_>>(), vec![1, 0]);
    assert_eq!(FallbackChain::new(&regional_source, 2).collect::<Vec<_>>(), vec![2, 1, 0]);
    // Out-of-bounds locale falls back directly to source 0.
    assert_eq!(FallbackChain::new(&regional_source, 99).collect::<Vec<_>>(), vec![0]);

    // Duplicate tags do not point to each other; regional children match first parent occurrence.
    let dupes = fallback_parents(["en", "ru", "ru", "fr", "fr", "fr-CA", "fr-CA"]);
    assert_eq!(FallbackChain::new(&dupes, 1).collect::<Vec<_>>(), vec![1, 0]);
    assert_eq!(FallbackChain::new(&dupes, 2).collect::<Vec<_>>(), vec![2, 0]);
    assert_eq!(FallbackChain::new(&dupes, 5).collect::<Vec<_>>(), vec![5, 3, 0]);
    assert_eq!(FallbackChain::new(&dupes, 6).collect::<Vec<_>>(), vec![6, 3, 0]);

    // Empty catalog produces an empty chain without panicking.
    let empty = fallback_parents(core::iter::empty::<&str>());
    assert!(FallbackChain::new(&empty, 0).next().is_none());
}

#[test]
fn get_isolated_skips_missing_keys_and_initializes_once_concurrently() {
    const THREADS: usize = 8;
    const MISSING: [u8; 8] = span(u32::MAX, 0);
    static SPANS: [[u8; 8]; 2] = [span(0, 4), MISSING];

    // Unloaded locale returns None without initializing isolated storage.
    let unloaded = Messages::later();
    assert_eq!(unloaded.get_isolated(0), None);
    assert!(unloaded.isolated.get().is_none());

    // Missing or out-of-bounds keys return None without allocating an isolated table.
    let messages = Messages::new("Save", SPANS.as_flattened());
    assert_eq!(messages.get_isolated(1), None);
    assert_eq!(messages.get_isolated(99), None);
    assert!(messages.isolated.get().is_none());

    // Concurrent first hits initialize the isolated table once and share the same &'static str.
    let start = Barrier::new(THREADS);
    let observed: Vec<&'static str> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let start = &start;
                let messages = &messages;
                scope.spawn(move || {
                    start.wait();
                    messages.get_isolated(0).unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert!(messages.isolated.get().is_some());
    let first = observed[0];
    assert_eq!(first, "\u{2066}Save\u{2069}");
    for seen in &observed {
        assert_eq!(*seen, first);
        assert_eq!(seen.as_ptr(), first.as_ptr());
    }
    assert_eq!(messages.get(0), Some("Save"));
    assert_eq!(messages.get_isolated(1), None);
}

#[test]
fn load_json_on_rtl_child_stores_only_own_keys_without_baking_ltr_fallback() {
    static EN_SPANS: [[u8; 8]; 2] = [span(0, 5), span(5, 4)];
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
    ];
    static MESSAGES: [Messages; 3] = [
        Messages::new("LocalSave", EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&["local", "save"], &[], &[], &LOCALES, &MESSAGES);

    CATALOG.load_json(2, r#"{"local": "مصري"}"#).expect("load ar-EG");
    assert_eq!(MESSAGES[2].get(0), Some("مصري"));
    assert_eq!(MESSAGES[2].get(1), None);
}

const PACKED_ZH: LocaleInfo = LocaleInfo::from_packed(concat!("zh", "zh-Hans", "简体中文"), 2, 7, false);
const _: () = {
    assert!(PACKED_ZH.id().len() == 2);
    assert!(PACKED_ZH.tag().len() == 7);
    assert!(PACKED_ZH.label().len() == 12);
    assert!(!PACKED_ZH.rtl());
};

const fn locales_is_const(catalog: &Catalog) -> &'static [LocaleInfo] {
    catalog.locales()
}

#[test]
fn packed_locale_info_matches_direct_and_handles_bounds() {
    let cases = [
        ("en", "en", "English", false, LocaleInfo::from_packed(concat!("en", "en", "English"), 2, 2, false)),
        ("zh", "zh-Hans", "简体中文", false, PACKED_ZH),
        ("ar", "ar", "العربية", true, LocaleInfo::from_packed(concat!("ar", "ar", "العربية"), 2, 2, true)),
        ("uz", "uz-Latn-UZ", "Oʻzbekcha", false, LocaleInfo::from_packed(concat!("uz", "uz-Latn-UZ", "Oʻzbekcha"), 2, 10, false)),
        ("", "", "", false, LocaleInfo::from_packed("", 0, 0, false)),
    ];
    for (id, tag, label, rtl, packed) in cases {
        let direct = LocaleInfo::new(id, tag, label, rtl);
        assert_eq!(packed.id(), direct.id());
        assert_eq!(packed.tag(), direct.tag());
        assert_eq!(packed.label(), direct.label());
        assert_eq!(packed.rtl(), direct.rtl());
        assert_eq!(format!("{packed:?}"), format!("{direct:?}"));
    }

    let mid_utf8 = LocaleInfo::from_packed("café", 4, 1, false);
    assert_eq!(mid_utf8.id(), "");
    assert_eq!(mid_utf8.tag(), "");
    assert_eq!(mid_utf8.label(), "");

    let overflow = LocaleInfo::from_packed("abc", u32::MAX, 2, true);
    assert_eq!(overflow.id(), "");
    assert_eq!(overflow.tag(), "");
    assert_eq!(overflow.label(), "");
    assert!(overflow.rtl());
}

#[test]
fn split_messages_and_packed_plurals_match_slice_catalog() {
    static KEYS: [&str; 4] = ["hello", "items.one", "items.other", "missing"];
    static PLURAL_FORMS: [[u32; 6]; 2] = [
        [u32::MAX; 6],
        [u32::MAX, 1, u32::MAX, u32::MAX, u32::MAX, 2],
    ];
    const PLURAL_POOL: &str = concat!("ghost", "items");
    static PLURAL_OFFS: [u32; 3] = [0, 5, 10];
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::from_packed(concat!("en", "en", "English"), 2, 2, false),
        LocaleInfo::from_packed(concat!("ar", "ar", "العربية"), 2, 2, true),
        LocaleInfo::from_packed(concat!("fr", "fr", "Français"), 2, 2, false),
    ];
    static EN_SPANS: [[u8; 8]; 4] = [span(0, 5), span(5, 6), span(11, 7), span(u32::MAX, 0)];
    static SOURCE: Messages = Messages::new("Hello1 itemn items", EN_SPANS.as_flattened());
    static LATER: [Messages; 2] = [const { Messages::later() }; 2];
    const WEB_POOL: &str = concat!(
        "i18n/ar.0123456789abcdef.txt",
        "i18n/ar.fedcba9876543210.spans",
        "i18n/fr.1111111111111111.txt",
        "i18n/fr.2222222222222222.spans",
    );
    static WEB_OFFS: [u32; 5] = [0, 28, 58, 86, 116];
    static CAT: Catalog = Catalog::new(&KEYS, &[], &PLURAL_FORMS, &LOCALES, &[])
        .with_packed_plurals(PLURAL_POOL, &PLURAL_OFFS)
        .with_split_messages(&SOURCE, &LATER, WEB_POOL, &WEB_OFFS);

    assert_eq!(locales_is_const(&CAT).len(), 3);
    assert!(CAT.present(0));
    assert!(!CAT.present(1));
    assert!(!CAT.present(2));
    assert!(!CAT.present(3));
    assert_eq!(CAT.missing_chain(2), vec![2]);
    assert_eq!(CAT.web_assets(0), None);
    assert_eq!(
        CAT.web_assets(1),
        Some(("i18n/ar.0123456789abcdef.txt", "i18n/ar.fedcba9876543210.spans"))
    );
    assert_eq!(
        CAT.web_assets(2),
        Some(("i18n/fr.1111111111111111.txt", "i18n/fr.2222222222222222.spans"))
    );
    assert_eq!(CAT.web_assets(3), None);
    assert_eq!(CAT.web_assets(usize::MAX), None);

    assert_eq!(CAT.load_json(0, r#"{"hello":"override"}"#), Ok(()));
    assert_eq!(CAT.revision(), 0);
    assert!(CAT.load_json(3, "{}").is_err());
    assert_eq!(CAT.load_json(2, r#"{"hello":"Bonjour"}"#), Ok(()));
    assert_eq!(CAT.revision(), 1);
    assert!(CAT.present(2));

    let i18n = I18n::new(&CAT);
    assert_eq!(i18n.text_in(0, Key::named(&KEYS, "hello")), "Hello");
    assert_eq!(i18n.text_in(1, Key::named(&KEYS, "hello")), "\u{2066}Hello\u{2069}");
    assert_eq!(i18n.text_in(2, Key::named(&KEYS, "hello")), "Bonjour");
    assert_eq!(CAT.plural_name(PluralKey(0)), "ghost");
    assert_eq!(CAT.plural_name(PluralKey(1)), "items");
    assert_eq!(CAT.plural_name(PluralKey(2)), "");
    assert_eq!(i18n.plural_form(PluralKey(1), PluralCategory::One), "1 item");
    assert_eq!(i18n.plural_form(PluralKey(0), PluralCategory::Other), "ghost");

    static EMPTY_PACKED: PackedKeys = PackedKeys::new(&[], b"", 0);
    static EMPTY_LATER: [Messages; 0] = [const { Messages::later() }; 0];
    static EMPTY_SOURCE: Messages = Messages::new("", &[]);
    static EMPTY_OFFS: [u32; 1] = [0];
    static SINGLE_LOC: [LocaleInfo; 1] = [LocaleInfo::from_packed(concat!("en", "en", "English"), 2, 2, false)];
    static EMPTY_CAT: Catalog = Catalog::new_packed(EMPTY_PACKED, &[], &[], &SINGLE_LOC, &[])
        .with_packed_plurals("", &EMPTY_OFFS)
        .with_split_messages(&EMPTY_SOURCE, &EMPTY_LATER, "", &EMPTY_OFFS);
    assert_eq!(EMPTY_CAT.plural_name(PluralKey(0)), "");
    assert_eq!(EMPTY_CAT.web_assets(0), None);
    assert_eq!(EMPTY_CAT.web_assets(1), None);
    assert!(EMPTY_CAT.present(0));
    assert!(!EMPTY_CAT.present(1));
}

#[test]
fn packed_embedded_messages_and_malformed_offsets() {
    static KEYS: [&str; 2] = ["greeting", "only_en"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::from_packed(concat!("en", "en", "English"), 2, 2, false),
        LocaleInfo::from_packed(concat!("ar", "ar", "العربية"), 2, 2, true),
    ];
    static SLOTS: [Messages; 2] = [const { Messages::later() }; 2];
    const ALL_TEXT: &str = concat!("Hi", "Stay", "مرحبا");
    static TEXT_OFFS: [u32; 3] = [0, 6, 16];
    static ALL_SPANS: [[u8; 8]; 4] = [
        span(0, 2),
        span(2, 4),
        span(0, 10),
        span(u32::MAX, 0),
    ];
    static SPANS_OFFS: [u32; 3] = [0, 16, 32];
    static BAD_OFFS: [u32; 3] = [3, 1, 99];
    static CAT: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &[])
        .with_packed_plurals("café", &BAD_OFFS)
        .with_embedded_messages(ALL_TEXT, &TEXT_OFFS, ALL_SPANS.as_flattened(), &SPANS_OFFS, &SLOTS);

    assert!(CAT.present(0));
    assert!(CAT.present(1));
    assert!(!CAT.present(2));
    assert_eq!(CAT.web_assets(0), None);
    assert_eq!(CAT.web_assets(1), None);
    assert_eq!(CAT.load_json(0, r#"{"greeting":"X"}"#), Ok(()));
    assert_eq!(CAT.load_blob(1, "", &[]), Ok(()));
    assert_eq!(CAT.load_blob_owned(1, String::new(), Vec::new()), Ok(()));
    assert_eq!(CAT.revision(), 0);
    assert!(CAT.load_blob(2, "", &[]).is_err());

    let i18n = I18n::new(&CAT);
    assert_eq!(i18n.text_in(0, Key::named(&KEYS, "greeting")), "Hi");
    assert_eq!(i18n.text_in(1, Key::named(&KEYS, "greeting")), "مرحبا");
    assert_eq!(i18n.text_in(1, Key::named(&KEYS, "only_en")), "\u{2066}Stay\u{2069}");
    assert_eq!(CAT.plural_name(PluralKey(0)), "");
    assert_eq!(CAT.plural_name(PluralKey(1)), "");
    assert_eq!(CAT.plural_name(PluralKey(u32::MAX)), "");
}
