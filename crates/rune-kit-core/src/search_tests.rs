//! Unit tests for [`crate::search::Fold`]: canonical NFD/NFC equivalence, grapheme boundary
//! integrity, compatibility ligatures, Unicode full case folding, and Markdown integration.

use rune::text::segmenter::grapheme_indices;

use super::{Fold, FoldScratch, FoldSearcher, MID_GRAPHEME};

#[test]
fn issue_7769_nfd_and_ligature_reproductions() {
    let f = Fold::default();
    assert_eq!(f.find("koc\u{030C}ka", "kocka"), vec![0..7]);
    assert_eq!(f.find("cafe\u{0301}", "cafe"), vec![0..6]);
    assert_eq!(f.find("cafe\u{0301}", "café"), vec![0..6]);
    assert_eq!(f.find("café", "cafe\u{0301}"), vec![0..5]);
    assert_eq!(f.find("\u{FB01}rma", "firma"), vec![0..6]);
    assert_eq!(f.find("e\u{FB00}ect", "effect"), vec![0..7]);
}

#[test]
fn reordered_combining_marks_and_asymmetric_accents() {
    let f = Fold::default();
    // Combining acute (CCC 230) and dot below (CCC 220) in either order fold identically.
    assert_eq!(f.find("e\u{0301}\u{0323}", "e\u{0323}\u{0301}"), vec![0..5]);
    assert_eq!(f.find("e\u{0323}\u{0301}", "e\u{0301}\u{0323}"), vec![0..5]);
    // Precomposed 'ệ' (U+1EC7 = e + dot below + circumflex) matches both decomposed orders.
    assert_eq!(f.find("ệ", "e\u{0302}\u{0323}"), vec![0..3]);
    assert_eq!(f.find("ệ", "e\u{0323}\u{0302}"), vec![0..3]);
    assert_eq!(f.find("e\u{0302}\u{0323}", "ệ"), vec![0..5]);
    assert_eq!(f.find("e\u{0323}\u{0302}", "ệ"), vec![0..5]);
    assert_eq!(f.find("e\u{0302}\u{0323}", "e\u{0323}\u{0302}"), vec![0..5]);
    // Unaccented query covers the entire multi-mark grapheme; accented query skips plain text.
    assert_eq!(f.find("Ve\u{0302}\u{0323}t", "vet"), vec![0..7]);
    assert!(f.find("tieng", "tiếng").is_empty());
    assert!(f.find("cafe", "cafe\u{0301}").is_empty());
    // Cyrillic combining marks (0x0483..=0x0489, 0x2DE0..=0x2DFF) fold asymmetrically too.
    assert_eq!(f.find("а\u{0483}б", "аб"), vec![0..6]);
    assert!(f.find("аб", "а\u{0483}б").is_empty());
}

#[test]
fn mid_grapheme_boundaries_are_strictly_rejected() {
    let f = Fold::default();
    // "tiê" (e + U+0302) is a folded prefix of "tiếng" (e + U+0302 + U+0301), never a match.
    assert!(f.find("tiếng", "tiê").is_empty());
    // "하" (L + V) is a folded prefix of "한" (L + V + T), never a match.
    assert!(f.find("한", "하").is_empty());
    // Standalone combining mark never matches inside a composed or decomposed grapheme.
    assert!(f.find("cafe\u{0301}", "\u{0301}").is_empty());
    assert!(f.find("café", "\u{0301}").is_empty());
    // Katakana base never half-matches its voiced form.
    assert!(f.find("ガ", "カ").is_empty());
    assert!(f.find("カ\u{3099}", "カ").is_empty());
    // Rejected overlapping prefix must not skip a valid match right after it (KMP fallback).
    assert_eq!(f.find("éée", "ée"), vec![2..5]);
    assert_eq!(f.find("e\u{0301}e\u{0301}e", "ée"), vec![3..7]);
}

#[test]
fn hangul_and_kana_dakuten_canonical_and_width_equivalence() {
    let f = Fold::default();
    let nfd_han = "\u{1112}\u{1161}\u{11AB}";
    assert_eq!(f.find("한", nfd_han), vec![0..3]);
    assert_eq!(f.find(nfd_han, "한"), vec![0..9]);
    assert_eq!(f.find("한글", "\u{1112}\u{1161}\u{11AB}글"), vec![0..6]);

    // NFC katakana, NFD katakana + combining dakuten, and half-width katakana + voiced mark.
    let forms = ["ガ", "カ\u{3099}", "ｶﾞ"];
    for hay in forms {
        for needle in forms {
            assert_eq!(f.find(hay, needle), vec![0..hay.len()], "{hay:?} vs {needle:?}");
        }
    }
    // Handakuten across NFC, NFD, and half-width.
    let p_forms = ["パ", "ハ\u{309A}", "ﾊﾟ"];
    for hay in p_forms {
        for needle in p_forms {
            assert_eq!(f.find(hay, needle), vec![0..hay.len()], "{hay:?} vs {needle:?}");
        }
    }
    // Half-width dakuten on ワ/ヲ (ヷ/ヺ) and combining U+3099 fallback on unprecomposed kana.
    for forms in [["ヷ", "ワ\u{3099}", "ﾜﾞ"], ["ヺ", "ヲ\u{3099}", "ｦﾞ"]] {
        for hay in forms {
            for needle in forms {
                assert_eq!(f.find(hay, needle), vec![0..hay.len()], "{hay:?} vs {needle:?}");
            }
        }
    }
    assert_eq!(f.find("ｱﾞ", "ア\u{3099}"), vec![0..6]);
    assert_eq!(f.find("ア\u{3099}", "ｱﾞ"), vec![0..6]);
    assert_eq!(f.find("かﾞ", "が"), vec![0..6]);
    assert_eq!(f.find("はﾟ", "ぱ"), vec![0..6]);
    // Hiragana dakuten canonical equivalence stays distinct from katakana.
    assert_eq!(f.find("が", "か\u{3099}"), vec![0..3]);
    assert_eq!(f.find("か\u{3099}", "が"), vec![0..6]);
    assert!(f.find("ガ", "が").is_empty());
    assert_eq!(f.find("ﾃｽﾄ", "テスト"), vec![0..9]);
}

#[test]
fn turkic_dotted_and_dotless_i_nfc_and_nfd() {
    let default = Fold::default();
    // Both NFC 'İ' and NFD "I\u{0307}" fold to plain 'i' and keep queries unaccented.
    assert_eq!(default.find("İstanbul", "I\u{0307}stanbul"), vec![0..9]);
    assert_eq!(default.find("I\u{0307}stanbul", "İstanbul"), vec![0..10]);
    assert_eq!(default.find("I\u{0307}stanbul", "istanbul"), vec![0..10]);
    assert_eq!(default.find("İ café", "I\u{0307} cafe"), vec![0..8]);

    let tr = Fold::for_language("tr");
    assert_eq!(tr.find("İstanbul", "I\u{0307}stanbul"), vec![0..9]);
    assert_eq!(tr.find("I\u{0307}stanbul", "istanbul"), vec![0..10]);
    assert_eq!(tr.find("Istanbul", "ıstanbul"), vec![0..8]);
    assert!(tr.find("Istanbul", "istanbul").is_empty());
    assert!(tr.find("İstanbul", "ıstanbul").is_empty());
    // Circumflexed Î/î still match each other in Turkic mode.
    assert_eq!(tr.find("Îman", "îman"), vec![0..5]);
}

#[test]
fn compatibility_ligatures_and_widening_ranges() {
    let f = Fold::default();
    // All U+FB00..=U+FB06 ligatures match ASCII equivalents in both directions.
    for (lig, ascii) in [
        ("\u{FB00}", "ff"),
        ("\u{FB01}", "fi"),
        ("\u{FB02}", "fl"),
        ("\u{FB03}", "ffi"),
        ("\u{FB04}", "ffl"),
        ("\u{FB05}", "st"),
        ("\u{FB06}", "st"),
    ] {
        assert_eq!(f.find(lig, ascii), vec![0..lig.len()], "{lig:?} vs {ascii:?}");
        assert_eq!(f.find(ascii, lig), vec![0..ascii.len()], "{ascii:?} vs {lig:?}");
    }

    // Prefix, suffix, interior, and non-overlapping deduplication inside ligatures.
    assert_eq!(f.find("\u{FB01}rma", "f"), vec![0..3]);
    assert_eq!(f.find("\u{FB01}rma", "fi"), vec![0..3]);
    assert_eq!(f.find("\u{FB01}rma", "ir"), vec![0..4]);
    assert_eq!(f.find("\u{FB01}rma", "rma"), vec![3..6]);

    assert_eq!(f.find("e\u{FB00}ect", "ef"), vec![0..4]);
    assert_eq!(f.find("e\u{FB00}ect", "fe"), vec![1..5]);
    assert_eq!(f.find("e\u{FB00}ect", "f"), vec![1..4]);

    assert_eq!(f.find("o\u{FB03}ce", "office"), vec![0..6]);
    assert_eq!(f.find("o\u{FB03}ce", "ff"), vec![1..4]);
    assert_eq!(f.find("o\u{FB03}ce", "fi"), vec![1..4]);
    assert_eq!(f.find("o\u{FB03}ce", "f"), vec![1..4]);
    assert_eq!(f.find("ba\u{FB04}e", "baffle"), vec![0..6]);
    assert_eq!(f.find("\u{FB05}op \u{FB06}op", "stop"), vec![0..5, 6..11]);

    // Adjacent ligature + plain letter produces two distinct non-overlapping matches.
    assert_eq!(f.find("\u{FB00}f", "f"), vec![0..3, 3..4]);
    assert_eq!(f.find("Straße", "ss"), vec![4..6]);
    assert_eq!(f.find("Straße", "s"), vec![0..1, 4..6]);
    assert_eq!(f.find("Æther", "aether"), vec![0..6]);
    assert_eq!(f.find("Æther", "et"), vec![0..3]);
    assert!(f.find("aether", "æther").is_empty());
}

#[test]
fn unicode_full_case_folding_and_crlf_offsets() {
    let f = Fold::default();
    // Long s, final sigma, Greek symbol variants, Armenian ligatures, and ŉ / ẚ.
    assert_eq!(f.find("\u{017F}ong", "song"), vec![0..5]);
    assert_eq!(f.find("ΟΣ ος οσ", "ος"), vec![0..4, 5..9, 10..14]);
    assert_eq!(f.find("ϐϑϕϖϰϱϵι", "βθφπκρει"), vec![0.."ϐϑϕϖϰϱϵι".len()]);
    assert_eq!(f.find("\u{0587}", "\u{0565}\u{0582}"), vec![0..2]);
    assert_eq!(f.find("\u{FB13}\u{FB14}\u{FB15}\u{FB16}\u{FB17}", "մնմեմիվնմխ"), vec![0..15]);
    assert_eq!(f.find("\u{0149}", "\u{02BC}n"), vec![0..2]);
    assert_eq!(f.find("\u{1E9A}", "a\u{02BE}"), vec![0..3]);

    // Greek combining ypogegrammeni (U+0345) folds to 'ι' in both stripped and accented modes.
    assert_eq!(f.find("ᾳ", "αι"), vec![0..3]);
    assert_eq!(f.find("αι", "ᾳ"), vec![0..4]);
    assert_eq!(f.find("ᾼ", "αι"), vec![0..3]);
    assert_eq!(f.find("α\u{0345}", "αι"), vec![0..4]);
    assert_eq!(f.find("ᾳ", "α"), vec![0..3]);
    assert_eq!(f.find("ᾳ", "ι"), vec![0..3]);
    assert_eq!(f.find("ᾄ", "ἄι"), vec![0..3]);
    assert_eq!(f.find("ἄι", "ᾄ"), vec![0..5]);
    assert_eq!(f.find("ᾄ", "αι"), vec![0..3]);
    assert_eq!(f.find("ᾄ", "ᾳ"), vec![0..3]);
    assert!(f.find("αι", "ᾄ").is_empty());
    assert!(f.find("ᾄ", "α\u{0313}").is_empty());

    // Historic Cyrillic CaseFolding status-C variants (U+1C80..=U+1C88).
    let cyr_variants = "\u{1C80}\u{1C81}\u{1C82}\u{1C83}\u{1C84}\u{1C85}\u{1C86}\u{1C87}\u{1C88}";
    let cyr_folded = "вдосттъѣꙋ";
    assert_eq!(f.find(cyr_variants, cyr_folded), vec![0..cyr_variants.len()]);
    assert_eq!(f.find(cyr_folded, cyr_variants), vec![0..cyr_folded.len()]);

    // CRLF inside non-ASCII text keeps byte-exact offsets for '\r' and '\n'.
    let crlf = "café\r\nb";
    assert_eq!(f.find(crlf, "\r"), vec![5..6]);
    assert_eq!(f.find(crlf, "\n"), vec![6..7]);
    assert_eq!(f.find(crlf, "cafe\r\nb"), vec![0..8]);
}

#[cfg(feature = "markdown")]
#[test]
fn markdown_find_folded_round_trips_nfd_and_ligatures() {
    use crate::{Case, Markdown};

    let src = "See **cafe\u{0301}** and *\u{FB01}rma* for koc\u{030C}ka e\u{FB00}ect.";
    let fold = Case::Folded(Fold::default());

    let cafe = Markdown::find(src, "café", fold);
    assert_eq!(cafe.len(), 1);
    assert_eq!(&src[cafe[0][0].clone()], "cafe\u{0301}");

    let firma = Markdown::find(src, "firma", fold);
    assert_eq!(firma.len(), 1);
    assert_eq!(&src[firma[0][0].clone()], "\u{FB01}rma");

    let kocka = Markdown::find(src, "kocka", fold);
    assert_eq!(kocka.len(), 1);
    assert_eq!(&src[kocka[0][0].clone()], "koc\u{030C}ka");

    let effect = Markdown::find(src, "effect", fold);
    assert_eq!(effect.len(), 1);
    assert_eq!(&src[effect[0][0].clone()], "e\u{FB00}ect");
}

fn slow_fold_ref(turkic: bool, s: &str, strip: bool) -> (String, Vec<usize>) {
    let mut scratch = FoldScratch::default();
    scratch.hay.reserve(s.len());
    scratch.map.reserve(s.len() + 1);
    for (at, g) in grapheme_indices(s) {
        if g.len() == 1 {
            let b = g.as_bytes()[0];
            scratch.map.push(at);
            if b == b'I' && turkic {
                scratch.hay.push('ı');
                scratch.map.resize(scratch.hay.len(), MID_GRAPHEME);
            } else {
                scratch.hay.push(b.to_ascii_lowercase() as char);
            }
        } else if g == "\r\n" {
            scratch.hay.push('\r');
            scratch.map.push(at);
            scratch.hay.push('\n');
            scratch.map.push(at + 1);
        } else {
            scratch.fold_grapheme(turkic, at, g, strip);
        }
    }
    scratch.map.push(s.len());
    (scratch.hay, scratch.map)
}

#[test]
fn ascii_run_fast_forward_matches_grapheme_reference() {
    let samples = [
        "",
        "a",
        "A",
        "I",
        "II",
        "AI",
        "IA",
        "AIBC",
        "AI\u{0307}BC",
        "I\u{0307}",
        "e\u{0301}",
        "ae\u{0301}",
        "abce\u{0301}",
        "e\u{0301}a",
        "e\u{0301}ab",
        "e\u{0301}ab\u{0301}",
        "XYe\u{0301}éZ",
        "\r",
        "\n",
        "\r\n",
        "a\r",
        "a\n",
        "a\r\n",
        "a\r\nb",
        "abc\r\r\ndef",
        "\r\r\n",
        "a\u{0301}\r\nb",
        "café\nworld",
        "café\r\nb",
        "a\n\u{0301}",
        "\u{202f}",
        "a\u{202f}code\u{202f}b",
        "Use \u{202f}\u{202f}CODE\u{202f}\u{202f} and Café!",
        "\u{200b}\u{202f}\u{202f}\u{2066}foo\u{2069}\u{202f}\u{202f}\u{200b}",
        "\u{0600}12",
        "\u{1F1E6}a\u{1F1E7}\u{1F1E8}",
        "\u{1F1E6}\u{1F1E7}ab",
        "#\u{FE0F}\u{20E3}x",
        "İ",
        "İstanbul",
        "Istanbul",
        "ıstanbul",
        "éée",
        "e\u{0301}e\u{0301}e",
        "tiếng",
        "o\u{FB03}ce",
        "Straße",
    ];
    let mut scratch = FoldScratch::default();
    for turkic in [false, true] {
        for strip in [false, true] {
            for s in samples {
                let (want_hay, want_map) = slow_fold_ref(turkic, s, strip);
                scratch.fold_into(turkic, s, strip);
                assert_eq!(
                    (&scratch.hay, &scratch.map),
                    (&want_hay, &want_map),
                    "turkic={turkic} strip={strip} input={s:?}",
                );
            }
        }
    }
}

#[test]
fn fold_scratch_reuses_buffers_and_isolates_calls() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FoldSearcher>();
    assert_send_sync::<FoldScratch>();

    let mut scratch = FoldScratch::new();
    let searcher = FoldSearcher::new(Fold::default(), "cafe");
    assert_eq!(searcher.fold(), Fold::default());
    assert!(!searcher.is_empty());
    assert!(FoldSearcher::new(Fold::default(), "").is_empty());

    let long = format!("{} \u{202f}cafe\u{0301}\u{202f} {}", "prefix ".repeat(32), "suffix ".repeat(32));
    let first = searcher.find(&long, &mut scratch);
    assert_eq!(first.len(), 1);
    assert_eq!(&long[first[0].clone()], "cafe\u{0301}");

    let hay_cap = scratch.hay.capacity();
    let hay_ptr = scratch.hay.as_ptr();
    let map_cap = scratch.map.capacity();
    let map_ptr = scratch.map.as_ptr();
    assert!(hay_cap >= long.len());
    assert!(map_cap >= long.len() + 1);

    let short_miss = "only \u{202f}plain\u{202f} text";
    assert!(searcher.find(short_miss, &mut scratch).is_empty());
    assert!(!searcher.contains(short_miss, &mut scratch));
    assert_eq!(scratch.hay.capacity(), hay_cap);
    assert_eq!(scratch.hay.as_ptr(), hay_ptr);
    assert_eq!(scratch.map.capacity(), map_cap);
    assert_eq!(scratch.map.as_ptr(), map_ptr);

    let short_hit = "a \u{202f}Café\u{202f} and cafe\u{0301}";
    let mut into = Vec::new();
    searcher.find_into(short_hit, &mut scratch, &mut into);
    assert_eq!(into.len(), 2);
    assert_eq!(&short_hit[into[0].clone()], "Café");
    assert_eq!(&short_hit[into[1].clone()], "cafe\u{0301}");
    assert_eq!(scratch.hay.capacity(), hay_cap);
    assert_eq!(scratch.hay.as_ptr(), hay_ptr);
    assert_eq!(scratch.map.capacity(), map_cap);
    assert_eq!(scratch.map.as_ptr(), map_ptr);
    assert_eq!(scratch.pi.capacity(), 0, "KMP table stays unallocated until a mid-grapheme rejection");

    // Rejected mid-grapheme matches enter KMP and reuse `scratch.pi` without reallocating.
    let kmp = FoldSearcher::new(Fold::default(), "ée");
    assert_eq!(kmp.find("éée", &mut scratch), vec![2..5]);
    let pi_cap = scratch.pi.capacity();
    let pi_ptr = scratch.pi.as_ptr();
    assert!(pi_cap >= 4);
    assert_eq!(kmp.find("éée", &mut scratch), vec![2..5]);
    assert!(kmp.contains("éée", &mut scratch));
    assert!(!kmp.contains("éé", &mut scratch));
    assert_eq!(scratch.pi.capacity(), pi_cap);
    assert_eq!(scratch.pi.as_ptr(), pi_ptr);
}

#[test]
fn contains_short_circuit_matches_find_parity() {
    let mut scratch = FoldScratch::default();
    let cases = [
        (Fold::default(), "café café café", "cafe"),
        (Fold::default(), "café", "cafe\u{0301}"),
        (Fold::default(), "tiếng", "tiê"),
        (Fold::default(), "éée", "ée"),
        (Fold::default(), "e\u{0301}e\u{0301}e", "ée"),
        (Fold::default(), "a\u{202f}code\u{202f}b", "CODE"),
        (Fold::default(), "café\r\nb", "cafe\r\nb"),
        (Fold::default(), "café\r\nb", "\r"),
        (Fold::default(), "café\r\nb", "\n"),
        (Fold::default(), "", "café"),
        (Fold::default(), "Hello World", "world"),
        (Fold::default(), "Hello World", "missing"),
        (Fold::for_language("tr"), "Istanbul", "ıstanbul"),
        (Fold::for_language("tr"), "Istanbul", "istanbul"),
        (Fold::for_language("tr"), "İstanbul", "istanbul"),
        (Fold::for_language("tr"), "I\u{0307}stanbul", "istanbul"),
        (Fold::for_language("tr"), "AI\u{0307}BC", "aibc"),
        (Fold::for_language("tr"), "AIBC", "aıbc"),
        (Fold::for_language("tr"), "AIBC", "aibc"),
    ];
    for (fold, text, query) in cases {
        let searcher = FoldSearcher::new(fold, query);
        let found = fold.find(text, query);
        assert_eq!(searcher.find(text, &mut scratch), found, "{fold:?} {text:?} {query:?}");
        assert_eq!(searcher.contains(text, &mut scratch), !found.is_empty(), "{fold:?} {text:?} {query:?}");
        if !query.trim().is_empty() {
            assert_eq!(fold.contains(text, query), !found.is_empty(), "{fold:?} {text:?} {query:?}");
        }
    }
    let f = Fold::default();
    assert!(f.contains("", ""));
    assert!(f.contains("", "   "));
    assert!(f.contains("café", "  cafe  "));
    assert!(!FoldSearcher::new(f, "").contains("café", &mut scratch));
    assert!(!FoldSearcher::new(f, " ").contains("café", &mut scratch));
    assert!(FoldSearcher::new(f, " ").contains("café bar", &mut scratch));
}
