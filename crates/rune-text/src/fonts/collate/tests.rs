use std::cmp::Ordering;

use super::fallback;

fn sort_fallback<'a>(tag: Option<&str>, items: &[&'a str]) -> Vec<&'a str> {
    let mut out = items.to_vec();
    out.sort_by(|a, b| fallback::compare(a, b, tag).then_with(|| a.cmp(b)));
    out
}

#[test]
fn fallback_matches_turkish_alphabet_and_dotted_dotless_i() {
    // Issue #4662 repro: `I` lowercases to dotless `ı` (`l` < `r`, so `ılık` < `Irmak`).
    assert_eq!(
        sort_fallback(Some("tr"), &["Zemin", "Çizim", "Dere", "Şev", "Sokak", "ılık", "Irmak"]),
        ["Çizim", "Dere", "ılık", "Irmak", "Sokak", "Şev", "Zemin"],
    );
    // Issue #810 Turkish table.
    assert_eq!(
        sort_fallback(Some("tr-TR"), &["zeytin", "İz", "ilik", "Işık", "ılık"]),
        ["ılık", "Işık", "ilik", "İz", "zeytin"],
    );
    // Azerbaijani shares Turkish dotted/dotless `I` and `ç/ğ/ö/ş/ü`.
    assert_eq!(
        sort_fallback(Some("az"), &["z", "İz", "ılık", "ğ", "g", "h", "ç", "c", "d"]),
        ["c", "ç", "d", "g", "ğ", "h", "ılık", "İz", "z"],
    );
}

#[test]
fn fallback_matches_german_swedish_danish_spanish_french_and_polish() {
    // German: umlauts beside base letters (`#810`).
    assert_eq!(
        sort_fallback(Some("de"), &["Zebra", "Öl", "Ober", "Arbeit", "Äpfel", "apfel"]),
        ["apfel", "Äpfel", "Arbeit", "Ober", "Öl", "Zebra"],
    );
    assert_eq!(
        sort_fallback(Some("de"), &["strassen", "straße", "strasse"]),
        ["strasse", "straße", "strassen"],
    );
    // Swedish / Finnish: å < ä < ö after z (`#810`).
    assert_eq!(
        sort_fallback(Some("sv"), &["Örn", "Äpple", "År", "Zebra", "Ost", "apple"]),
        ["apple", "Ost", "Zebra", "År", "Äpple", "Örn"],
    );
    // Danish / Norwegian: æ < ø < å after z.
    assert_eq!(
        sort_fallback(Some("nb"), &["år", "ørn", "ære", "zebra", "ape"]),
        ["ape", "zebra", "ære", "ørn", "år"],
    );
    // Spanish: n < ñ < o.
    assert_eq!(
        sort_fallback(Some("es"), &["zapato", "ñandú", "nube", "oso", "niño"]),
        ["niño", "nube", "ñandú", "oso", "zapato"],
    );
    // French: accents before z, acute before grave before circumflex before diaeresis.
    assert_eq!(
        sort_fallback(Some("fr"), &["zèbre", "école", "ecole", "été", "arbre", "ça", "chat", "côte", "coté"]),
        ["arbre", "ça", "chat", "coté", "côte", "ecole", "école", "été", "zèbre"],
    );
    assert_eq!(
        sort_fallback(Some("fr"), &["ë", "ê", "è", "é", "e"]),
        ["e", "é", "è", "ê", "ë"],
    );
    // Polish: primary tailored letters.
    assert_eq!(
        sort_fallback(Some("pl"), &["ż", "ź", "z", "ł", "l", "m", "ć", "c", "d", "ą", "a", "b"]),
        ["a", "ą", "b", "c", "ć", "d", "l", "ł", "m", "z", "ź", "ż"],
    );
    // Czech, South Slavic, Estonian, Hungarian, Icelandic spot checks.
    assert_eq!(sort_fallback(Some("cs"), &["d", "č", "c", "s", "ř", "r"]), ["c", "č", "d", "r", "ř", "s"]);
    assert_eq!(sort_fallback(Some("hr"), &["d", "ć", "č", "c", "e", "đ"]), ["c", "č", "ć", "d", "đ", "e"]);
    assert_eq!(sort_fallback(Some("et"), &["t", "ž", "z", "š", "s", "x", "ü", "ö", "ä", "õ", "w"]), ["s", "š", "z", "ž", "t", "w", "õ", "ä", "ö", "ü", "x"]);
    assert_eq!(sort_fallback(Some("hu"), &["p", "ő", "ö", "ó", "o"]), ["o", "ó", "ö", "ő", "p"]);
    assert_eq!(sort_fallback(Some("is"), &["ö", "æ", "þ", "z", "e", "ð", "d"]), ["d", "ð", "e", "z", "þ", "æ", "ö"]);
}

#[test]
fn fallback_root_places_non_ascii_latin_before_z() {
    for ch in ["ä", "é", "ç", "ğ", "ı", "İ", "ö", "ş", "ü", "ñ", "ł", "ø", "ș", "ț", "đ", "ă", "ệ"] {
        assert_eq!(
            fallback::compare(ch, "z", None),
            Ordering::Less,
            "expected {ch:?} < \"z\" in root ordering",
        );
    }
    // Unknown / missing language tags fall back cleanly to root ordering.
    assert_eq!(fallback::compare("école", "zebra", Some("xx-ZZ")), Ordering::Less);
    assert_eq!(fallback::compare("äpfel", "zebra", Some("")), Ordering::Less);
}

#[test]
fn fallback_natural_digits_and_large_numbers() {
    assert_eq!(
        sort_fallback(Some("en"), &["readme.txt", "README.md", "file10.rs", "file2.rs", "file1.rs", "File1.rs"]),
        ["File1.rs", "file1.rs", "file2.rs", "file10.rs", "README.md", "readme.txt"],
    );
    assert_eq!(
        sort_fallback(None, &["file10", "file2", "file002", "file1", "file01"]),
        ["file01", "file1", "file002", "file2", "file10"],
    );
    // Larger than u128::MAX — must compare cleanly without overflow.
    let big_a = "v9999999999999999999999999999999999999999";
    let big_b = "v10000000000000000000000000000000000000000";
    assert_eq!(fallback::compare(big_a, big_b, None), Ordering::Less);
}

#[test]
fn fallback_nfc_nfd_and_fullwidth_equivalence() {
    assert_eq!(fallback::compare("café", "cafe\u{0301}", Some("fr")), Ordering::Equal);
    assert_eq!(fallback::compare("Äpfel", "A\u{0308}pfel", Some("de")), Ordering::Equal);
    assert_eq!(fallback::compare("Äpple", "A\u{0308}pple", Some("sv")), Ordering::Equal);
    assert_eq!(fallback::compare("Çizim", "C\u{0327}izim", Some("tr")), Ordering::Equal);
    assert_eq!(fallback::compare("İz", "I\u{0307}z", Some("tr")), Ordering::Equal);
    assert_eq!(fallback::compare("İz", "iz", Some("tr")), Ordering::Equal);
    assert_eq!(fallback::compare("ñandú", "n\u{0303}andu\u{0301}", Some("es")), Ordering::Equal);
    assert_eq!(fallback::compare("ē", "e\u{0304}", None), Ordering::Equal);
    assert_eq!(fallback::compare("ａ", "a", Some("en")), Ordering::Equal);
    assert_eq!(fallback::compare("ＡＢＣ", "abc", Some("en")), Ordering::Equal);
}

#[test]
fn fallback_handles_empty_and_nul_byte_strings() {
    assert_eq!(fallback::compare("", "", None), Ordering::Equal);
    assert_eq!(fallback::compare("", "\0", None), Ordering::Less);
    assert_eq!(fallback::compare("\0", "a", None), Ordering::Less);
    assert_eq!(fallback::compare("a\0b", "a\0c", None), Ordering::Less);
    assert_eq!(fallback::compare("a\0", "a", None), Ordering::Greater);
    assert_eq!(fallback::compare("a\x002", "a\x0010", None), Ordering::Less);
}

#[test]
fn fallback_is_strict_total_order_across_languages() {
    let corpus = [
        "",
        "\0",
        "a\0",
        "a\0b",
        "a\0c",
        " ",
        "-",
        ".",
        "_",
        "0",
        "00",
        "1",
        "01",
        "2",
        "10",
        "a",
        "A",
        "ａ",
        "ä",
        "a\u{0308}",
        "å",
        "æ",
        "ae",
        "ç",
        "c\u{0327}",
        "e",
        "é",
        "e\u{0301}",
        "è",
        "i",
        "I",
        "ı",
        "İ",
        "I\u{0307}",
        "n",
        "ñ",
        "ö",
        "ø",
        "s",
        "ss",
        "ß",
        "ş",
        "z",
        "Z",
        "file1",
        "File2",
        "file10",
        "\u{0301}",
        "α",
        "я",
        "中",
    ];
    for tag in [None, Some("en"), Some("tr"), Some("sv"), Some("nb"), Some("de"), Some("es"), Some("fr"), Some("pl"), Some("et")] {
        let cmp = |x: &str, y: &str| fallback::compare(x, y, tag).then_with(|| x.cmp(y));
        for &a in &corpus {
            assert_eq!(cmp(a, a), Ordering::Equal, "reflexivity failed for {a:?} in {tag:?}");
            for &b in &corpus {
                let ab = cmp(a, b);
                let ba = cmp(b, a);
                assert_eq!(ab, ba.reverse(), "antisymmetry failed for ({a:?}, {b:?}) in {tag:?}");
                if ab == Ordering::Equal {
                    assert_eq!(a, b, "totality failed for distinct ({a:?}, {b:?}) in {tag:?}");
                }
            }
        }
        // Sort once and verify every pair `(i < j)` compares `Less` (equivalent to transitivity
        // given irreflexivity and antisymmetry).
        let mut sorted = corpus.to_vec();
        sorted.sort_by(|a, b| cmp(a, b));
        for i in 0..sorted.len() {
            for j in (i + 1)..sorted.len() {
                assert_eq!(
                    cmp(sorted[i], sorted[j]),
                    Ordering::Less,
                    "transitivity failed for ({:?}, {:?}) in {tag:?}",
                    sorted[i],
                    sorted[j],
                );
            }
        }
    }
}

#[test]
fn locale_tag_helpers_parse_and_sanitize() {
    assert_eq!(fallback::bcp47_to_icu_id("en-US"), Some(b"en_US\0".to_vec()));
    assert_eq!(fallback::bcp47_to_icu_id("tr"), Some(b"tr\0".to_vec()));
    assert_eq!(fallback::bcp47_to_icu_id(""), None);
    assert_eq!(fallback::bcp47_to_icu_id("en\0US"), None);
    assert_eq!(fallback::bcp47_to_icu_id("en/US"), None);

    assert_eq!(fallback::parse_posix_lang("tr_TR.UTF-8"), Some("tr-TR".to_owned()));
    assert_eq!(fallback::parse_posix_lang("de_DE.utf8@euro"), Some("de-DE".to_owned()));
    assert_eq!(fallback::parse_posix_lang("C"), None);
    assert_eq!(fallback::parse_posix_lang("C.UTF-8"), None);
    assert_eq!(fallback::parse_posix_lang("POSIX"), None);
    assert_eq!(fallback::parse_posix_lang(""), None);

    let tr = fallback::posix_locale_candidates("tr");
    assert!(tr.contains(&b"tr_TR.UTF-8\0".to_vec()));
    assert!(tr.contains(&b"tr_TR.utf8\0".to_vec()));
    let de_at = fallback::posix_locale_candidates("de-AT");
    assert_eq!(de_at[0], b"de_AT.UTF-8\0");
    assert!(de_at.contains(&b"de_DE.UTF-8\0".to_vec()));
    assert!(fallback::posix_locale_candidates("123").is_empty());

    let mut folded = Vec::new();
    fallback::push_lowercase("IİI\u{0307}A", true, &mut folded);
    assert_eq!(std::str::from_utf8(&folded).unwrap(), "ıiia");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compare_names_respects_set_language_and_is_thread_safe() {
    use std::sync::Mutex;

    use super::compare_names;
    use crate::fonts::language::set_language;

    static LANG_GUARD: Mutex<()> = Mutex::new(());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_language(None);
        }
    }

    let _lock = LANG_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = Reset;

    let sorted = |lang: Option<&str>, items: &[&str]| -> Vec<String> {
        set_language(lang);
        let mut v: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
        v.sort_by(|a, b| compare_names(a, b));
        v
    };

    // Issue #4662 repro in Turkish.
    assert_eq!(
        sorted(Some("tr"), &["Zemin", "Çizim", "Dere", "Şev", "Sokak", "ılık", "Irmak"]),
        ["Çizim", "Dere", "ılık", "Irmak", "Sokak", "Şev", "Zemin"],
    );
    // German vs Swedish umlaut placement.
    assert_eq!(
        sorted(Some("de"), &["Zebra", "Öl", "Ober", "Arbeit", "Äpfel", "apfel"]),
        ["apfel", "Äpfel", "Arbeit", "Ober", "Öl", "Zebra"],
    );
    assert_eq!(
        sorted(Some("sv"), &["Örn", "Äpple", "Zebra", "Ost", "apple"]),
        ["apple", "Ost", "Zebra", "Äpple", "Örn"],
    );
    // English natural numeric ordering & accented letter before `z`.
    assert_eq!(
        sorted(Some("en"), &["file10.rs", "file2.rs", "file1.rs", "File1.rs", "zebra", "école"]),
        ["école", "File1.rs", "file1.rs", "file2.rs", "file10.rs", "zebra"],
    );
    // Invalid / unknown language tags do not panic and still sort accented letters before `z`.
    assert_eq!(compare_names("école", "zebra"), Ordering::Less);
    set_language(Some("not a tag!!!"));
    assert_eq!(compare_names("file2", "file10"), Ordering::Less);
    assert_eq!(compare_names("école", "zebra"), Ordering::Less);
    assert_eq!(compare_names("a\0b", "a\0c"), Ordering::Less);
    assert_eq!(compare_names("", ""), Ordering::Equal);

    // Concurrent calls across threads must not race or violate ordering.
    set_language(Some("tr"));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut v = vec!["Zemin", "Çizim", "Dere", "Şev", "Sokak", "ılık", "Irmak", "file10", "file2"];
                v.sort_by(|a, b| compare_names(a, b));
                assert_eq!(v, ["Çizim", "Dere", "file2", "file10", "ılık", "Irmak", "Sokak", "Şev", "Zemin"]);
            });
        }
    });
}
