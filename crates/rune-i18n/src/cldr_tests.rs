//! CLDR parity and edge-case tests covering cross-platform `Decimal`, BCP 47 parsing,
//! UTS #35 likely subtags, fallback chains, cardinal/ordinal plurals, decimal formatting,
//! numbering systems, and wide list formatting (including Spanish and Hebrew phonetic rules).

use crate::{Decimal, LocaleFormats, PluralCategory};

use super::{LocaleId, Resolved, parse_maximized_tag};

fn dec(s: &str) -> Decimal {
    Decimal::try_from_str(s).expect("valid decimal")
}

#[test]
fn decimal_round_trip_rounding_trim_and_pow10() {
    let mut d = Decimal::try_from_f64_round_trip(1.235).unwrap();
    assert_eq!(d.to_string(), "1.235");
    d.round_half_expand(-2);
    assert_eq!(d.to_string(), "1.24");

    let mut neg = Decimal::try_from_f64_round_trip(-1.235).unwrap();
    neg.round_half_expand(-2);
    assert_eq!(neg.to_string(), "-1.24");

    let mut carry = Decimal::try_from_f64_round_trip(9.999).unwrap();
    carry.round_half_expand(-2);
    assert_eq!(carry.to_string(), "10.00");
    carry.trim_end();
    assert_eq!(carry.to_string(), "10");

    let mut whole = dec("1235");
    whole.round_half_expand(1);
    assert_eq!(whole.to_string(), "1240");

    let mut small = dec("4");
    small.round_half_expand(1);
    assert_eq!(small.to_string(), "0");

    let mut neg_zero = Decimal::try_from_f64_round_trip(-0.0).unwrap();
    assert_eq!(neg_zero.to_string(), "-0");
    assert!(neg_zero.is_zero());
    neg_zero.trim_end();
    assert_eq!(neg_zero.to_string(), "-0");

    let mut tiny_neg = Decimal::try_from_f64_round_trip(-0.001).unwrap();
    tiny_neg.round_half_expand(-2);
    tiny_neg.trim_end();
    assert_eq!(tiny_neg.to_string(), "-0");

    assert!(Decimal::try_from_f64_round_trip(f64::NAN).is_err());
    assert!(Decimal::try_from_f64_round_trip(f64::INFINITY).is_err());
    assert!(Decimal::try_from_f64_round_trip(f64::NEG_INFINITY).is_err());

    let mut p = dec("123.45");
    p.multiply_pow10(-2);
    assert_eq!(p.to_string(), "1.2345");
    p.multiply_pow10(-3);
    assert_eq!(p.to_string(), "0.0012345");
    p.multiply_pow10(5);
    assert_eq!(p.to_string(), "123.45");
    p.multiply_pow10(3);
    assert_eq!(p.to_string(), "123450");

    let mut z = Decimal::from(0);
    z.multiply_pow10(-2);
    assert_eq!(z.to_string(), "0.00");
    z.trim_end();
    assert_eq!(z.to_string(), "0");
    z.multiply_pow10(3);
    assert_eq!(z.to_string(), "0");
}

#[test]
fn likely_subtags_and_fallback_chains_match_cldr() {
    let cases = [
        ("zh-TW", "zh", Some("Hant"), Some("TW")),
        ("zh-HK", "zh", Some("Hant"), Some("HK")),
        ("zh-CN", "zh", Some("Hans"), Some("CN")),
        ("zh-Hant", "zh", Some("Hant"), Some("TW")),
        ("zh", "zh", Some("Hans"), Some("CN")),
        ("yue-CN", "yue", Some("Hans"), Some("CN")),
        ("yue", "yue", Some("Hant"), Some("HK")),
        ("pa-PK", "pa", Some("Arab"), Some("PK")),
        ("pa-IN", "pa", Some("Guru"), Some("IN")),
        ("sr-ME", "sr", Some("Latn"), Some("ME")),
        ("sr-RS", "sr", Some("Cyrl"), Some("RS")),
        ("sr-Latn", "sr", Some("Latn"), Some("RS")),
        ("nb", "nb", Some("Latn"), Some("NO")),
        ("nn", "nn", Some("Latn"), Some("NO")),
        ("no", "no", Some("Latn"), Some("NO")),
        ("ca", "ca", Some("Latn"), Some("ES")),
        ("und-TW", "zh", Some("Hant"), Some("TW")),
        ("und-Hant", "zh", Some("Hant"), Some("TW")),
        ("und-Latn-US", "en", Some("Latn"), Some("US")),
        ("und", "und", None, None),
        ("en-Zzzz-ZZ", "en", Some("Latn"), Some("US")),
    ];
    for (input, l, s, r) in cases {
        let parsed = parse_maximized_tag(input).unwrap_or_else(|| panic!("failed to parse {input}"));
        assert_eq!(parsed.max_language.as_str(), l, "{input} lang");
        assert_eq!(parsed.max_script.as_ref().map(|x| x.as_str()), s, "{input} script");
        assert_eq!(parsed.max_region.as_ref().map(|x| x.as_str()), r, "{input} region");
    }

    let chain = |tag: &str| -> Vec<String> {
        let id = LocaleId::parse_or_und(tag);
        let mut out = Vec::new();
        id.for_each_fallback(|t| out.push(t.to_owned()));
        out
    };
    assert_eq!(chain("en-DE"), ["en-DE", "en-150", "en-001", "en", "und"]);
    assert_eq!(chain("en-GB"), ["en-GB", "en-001", "en", "und"]);
    assert_eq!(chain("es-MX"), ["es-MX", "es-419", "es", "und"]);
    assert_eq!(chain("pt-AO"), ["pt-AO", "pt-PT", "pt", "und"]);
    assert_eq!(chain("nb-NO"), ["nb-NO", "nb", "no", "und"]);
    assert_eq!(chain("sr-ME"), ["sr-ME", "sr-Latn", "und"]);
    assert_eq!(chain("sr-Latn-ME"), ["sr-ME", "sr-Latn", "und"]);
    assert_eq!(chain("sr-Cyrl-ME"), ["sr-Cyrl-ME", "sr", "und"]);
    assert_eq!(chain("zh-TW"), ["zh-TW", "zh-Hant", "und"]);
    assert_eq!(chain("zh-Hans-TW"), ["zh-Hans-TW", "zh", "und"]);
    assert_eq!(chain("hi-Latn-IN"), ["hi-Latn-IN", "hi-Latn", "en-IN", "en-001", "en", "und"]);
}

#[test]
fn bcp47_rejects_malformed_tags_and_extracts_numsys() {
    for bad in [
        "",
        "e",
        "12",
        "en-",
        "en--US",
        "en_US",
        "en-u",
        "en-x",
        "en-a-foo-a-bar",
        "en-u-123456789",
        "ca-ES-valencia-valencia",
    ] {
        assert!(parse_maximized_tag(bad).is_none(), "expected invalid tag: {bad:?}");
    }

    assert!(parse_maximized_tag("en-x-a-b").is_some());
    assert!(parse_maximized_tag("en-u-nu-thai").is_some());
    assert_eq!(LocaleId::parse_or_und("en-u-ca-gregory-nu-THAI").numsys(), Some("thai"));
    assert_eq!(LocaleId::parse_or_und("en-u-nu-latn-nu-arab").numsys(), Some("latn"));
    assert_eq!(LocaleId::parse_or_und("en-x-nu-thai").numsys(), None);
}

#[test]
fn cardinal_plurals_cover_cldr_families_and_huge_decimals() {
    use PluralCategory::*;

    let cases: &[(&str, &str, PluralCategory)] = &[
        // nb / nn inherit from no (n = 1)
        ("nb", "1", One),
        ("nb", "1.0", One),
        ("nb", "2", Other),
        ("nn", "1", One),
        ("nn", "0", Other),
        // pt-PT vs pt (pt-BR)
        ("pt-BR", "0", One),
        ("pt-BR", "1", One),
        ("pt-BR", "1.5", One),
        ("pt-BR", "1000000", Many),
        ("pt-PT", "0", Other),
        ("pt-PT", "1", One),
        ("pt-PT", "1.0", Other),
        ("pt-PT", "1000000", Many),
        ("pt-AO", "0", Other), // inherits pt-PT
        // es, it, ca
        ("es", "1", One),
        ("es", "1.0", One),
        ("es", "1.5", Other),
        ("es", "1000000", Many),
        ("es", "1000000.0", Other),
        ("it", "1", One),
        ("it", "1.0", Other),
        ("it", "2000000", Many),
        // cs / sk
        ("cs", "1", One),
        ("cs", "2", Few),
        ("cs", "5", Other),
        ("cs", "1.5", Many),
        // cy (all 6 forms)
        ("cy", "0", Zero),
        ("cy", "1", One),
        ("cy", "2", Two),
        ("cy", "3", Few),
        ("cy", "6", Many),
        ("cy", "4", Other),
        // ga
        ("ga", "1", One),
        ("ga", "2", Two),
        ("ga", "3", Few),
        ("ga", "7", Many),
        ("ga", "11", Other),
        // he
        ("he", "1", One),
        ("he", "0.5", One),
        ("he", "0.0", One),
        ("he", "0", Other),
        ("he", "2", Two),
        ("he", "3", Other),
        // lv
        ("lv", "0", Zero),
        ("lv", "10", Zero),
        ("lv", "11", Zero),
        ("lv", "0.11", Zero),
        ("lv", "1", One),
        ("lv", "21", One),
        ("lv", "0.1", One),
        ("lv", "0.01", One),
        ("lv", "2", Other),
        // mt
        ("mt", "1", One),
        ("mt", "2", Two),
        ("mt", "0", Few),
        ("mt", "3", Few),
        ("mt", "11", Many),
        ("mt", "20", Other),
        // ro
        ("ro", "1", One),
        ("ro", "0", Few),
        ("ro", "1.5", Few),
        ("ro", "19", Few),
        ("ro", "20", Other),
        ("ro", "101", Few),
        // sl
        ("sl", "1", One),
        ("sl", "101", One),
        ("sl", "2", Two),
        ("sl", "3", Few),
        ("sl", "1.5", Few),
        ("sl", "5", Other),
        // br
        ("br", "1", One),
        ("br", "71", Other),
        ("br", "2", Two),
        ("br", "72", Other),
        ("br", "9", Few),
        ("br", "19", Other),
        ("br", "1000000", Many),
        ("br", "1000000.5", Other),
        // East Asian invariant
        ("ja", "1", Other),
        ("zh", "1", Other),
        ("ko", "1", Other),
        // da
        ("da", "1", One),
        ("da", "0.1", One),
        ("da", "1.5", One),
        ("da", "2.1", Other),
        // be (n operand: 1.0 -> One, 1.5 -> Other)
        ("be", "1.0", One),
        ("be", "1.5", Other),
        ("be", "2", Few),
        ("be", "5", Many),
        // Arbitrary-length 40+ digit integer & fraction decimals
        ("ru", "1234567890123456789012345678901234567821", One),
        ("ru", "1234567890123456789012345678901234567811", Many),
        ("fr", "123456789012345678901234567890000000", Many),
        ("fr", "123456789012345678901234567890000001", Other),
        ("hr", "0.000000000000000000000000000000000000021", One),
        ("hr", "0.000000000000000000000000000000000000011", Other),
        ("is", "0.00000000000000000000000000000000000002100", One),
    ];
    for &(loc, num, expected) in cases {
        let f = LocaleFormats::new(loc);
        assert_eq!(f.plural_decimal(&dec(num)), expected, "{loc} cardinal({num})");
    }
}

#[test]
fn ordinal_plurals_cover_cldr_families() {
    use PluralCategory::*;

    let cases: &[(&str, u64, PluralCategory)] = &[
        ("en", 1, One),
        ("en", 2, Two),
        ("en", 3, Few),
        ("en", 11, Other),
        ("en", 12, Other),
        ("en", 13, Other),
        ("en", 21, One),
        ("fr", 1, One),
        ("fr", 2, Other),
        ("de", 1, Other),
        ("ja", 1, Other),
        ("sv", 1, One),
        ("sv", 2, One),
        ("sv", 11, Other),
        ("sv", 22, One),
        ("it", 8, Many),
        ("it", 11, Many),
        ("it", 80, Many),
        ("it", 800, Many),
        ("it", 1, Other),
        ("cy", 0, Zero),
        ("cy", 7, Zero),
        ("cy", 1, One),
        ("cy", 2, Two),
        ("cy", 3, Few),
        ("cy", 5, Many),
        ("cy", 10, Other),
        ("hi", 1, One),
        ("hi", 2, Two),
        ("hi", 4, Few),
        ("hi", 6, Many),
        ("hi", 5, Other),
        ("uk", 3, Few),
        ("uk", 13, Other),
        ("uk", 23, Few),
        ("ca", 1, One),
        ("ca", 2, Two),
        ("ca", 3, One),
        ("ca", 4, Few),
        ("ca", 5, Other),
        ("hu", 1, One),
        ("hu", 5, One),
        ("hu", 2, Other),
    ];
    for &(loc, n, expected) in cases {
        assert_eq!(LocaleFormats::new(loc).ordinal(n), expected, "{loc} ordinal({n})");
    }
}

#[test]
fn decimal_formatting_respects_grouping_min_affixes_and_numsys() {
    // Indic secondary grouping (3, 2)
    let hi = LocaleFormats::new("hi");
    assert_eq!(hi.integer(1_234_567), "12,34,567");
    assert_eq!(hi.integer(1_234), "1,234");

    // Spanish minimum grouping digits = 2 vs Mexican Spanish (es-419) = 1
    let es = LocaleFormats::new("es");
    assert_eq!(es.integer(1_234), "1234");
    assert_eq!(es.integer(12_345), "12.345");
    let es_mx = LocaleFormats::new("es-MX");
    assert_eq!(es_mx.integer(1_234), "1,234");
    assert_eq!(es_mx.decimal(12.5, 2), "12.5");

    // French NNBSP grouping & Swiss German apostrophe
    assert_eq!(LocaleFormats::new("fr-FR").integer(1_234_567), "1\u{202F}234\u{202F}567");
    assert_eq!(LocaleFormats::new("de-CH").integer(1_234_567), "1'234'567");

    // True minus sign U+2212 in Swedish & Finnish
    assert_eq!(LocaleFormats::new("sv").integer(-1_234), "\u{2212}1\u{00A0}234");
    assert_eq!(LocaleFormats::new("fi").integer(-42), "\u{2212}42");

    // Arabic Egypt native Arabic-Indic digits + ALM minus prefix + Arabic separators
    let ar_eg = LocaleFormats::new("ar-EG");
    assert_eq!(ar_eg.integer(1_234), "١٬٢٣٤");
    assert_eq!(ar_eg.decimal(-1.5, 2), "\u{061C}-١٫٥");
    // Explicit -u-nu-latn override
    let ar_eg_latn = LocaleFormats::new("ar-EG-u-nu-latn");
    assert_eq!(ar_eg_latn.integer(1_234), "1,234");
    assert_eq!(ar_eg_latn.integer(-5), "\u{200E}-5");

    // Explicit -u-nu-thai and non-contiguous -u-nu-hanidec
    assert_eq!(LocaleFormats::new("en-u-nu-thai").integer(1_029), "๑,๐๒๙");
    assert_eq!(LocaleFormats::new("zh-u-nu-hanidec").integer(1_029), "一,〇二九");
    // Unknown numbering system falls back to locale default
    assert_eq!(LocaleFormats::new("en-u-nu-wxyz").integer(1_234), "1,234");
}

#[test]
fn list_formatting_covers_locales_suffixes_and_phonetic_rules() {
    // US vs GB (Oxford comma)
    assert_eq!(LocaleFormats::new("en-US").list(&["a", "b", "c"]), "a, b, and c");
    assert_eq!(LocaleFormats::new("en-GB").list(&["a", "b", "c"]), "a, b and c");
    assert_eq!(LocaleFormats::new("en-GB").list_or(&["a", "b", "c"]), "a, b or c");

    // CJK, Arabic, Russian, French, Japanese
    assert_eq!(LocaleFormats::new("ja").list(&["a", "b", "c"]), "a、b、c");
    assert_eq!(LocaleFormats::new("ja").list_or(&["a", "b"]), "aまたはb");
    assert_eq!(LocaleFormats::new("ja").list_or(&["a", "b", "c"]), "a、b、またはc");
    assert_eq!(LocaleFormats::new("zh-CN").list(&["a", "b", "c"]), "a、b和c");
    assert_eq!(LocaleFormats::new("zh-HK").list(&["a", "b", "c"]), "a、b及c");
    assert_eq!(LocaleFormats::new("fr").list(&["a", "b", "c"]), "a, b et c");
    assert_eq!(LocaleFormats::new("ru").list(&["a", "b", "c"]), "a, b и c");

    // Spanish y -> e phonetic rule (and hia/hie diphthong exclusion)
    let es = LocaleFormats::new("es");
    assert_eq!(es.list(&["a", "b"]), "a y b");
    assert_eq!(es.list(&["a", "isla"]), "a e isla");
    assert_eq!(es.list(&["a", "Isla"]), "a e Isla");
    assert_eq!(es.list(&["a", "historia"]), "a e historia");
    assert_eq!(es.list(&["a", "hielo"]), "a y hielo");
    assert_eq!(es.list(&["a", "hiato"]), "a y hiato");
    assert_eq!(es.list(&["a", "hi"]), "a e hi");
    assert_eq!(es.list(&["a", "b", "iglesia"]), "a, b e iglesia");
    // Regional Spanish inherits Spanish phonetic rule
    assert_eq!(LocaleFormats::new("es-MX").list(&["a", "isla"]), "a e isla");

    // Spanish o -> u phonetic rule
    assert_eq!(es.list_or(&["a", "b"]), "a o b");
    assert_eq!(es.list_or(&["a", "oso"]), "a u oso");
    assert_eq!(es.list_or(&["a", "hora"]), "a u hora");
    assert_eq!(es.list_or(&["a", "8"]), "a u 8");
    assert_eq!(es.list_or(&["a", "80"]), "a u 80");
    assert_eq!(es.list_or(&["a", "11"]), "a u 11");
    assert_eq!(es.list_or(&["a", "11,5"]), "a u 11,5");
    assert_eq!(es.list_or(&["a", "11.000"]), "a u 11.000");
    assert_eq!(es.list_or(&["a", "11000"]), "a u 11000");
    assert_eq!(es.list_or(&["a", "110"]), "a o 110");
    assert_eq!(es.list_or(&["a", "1100"]), "a o 1100");
    assert_eq!(es.list_or(&["a", "11.5"]), "a o 11.5");

    // Hebrew non-breaking hyphen U+2011 before non-Hebrew script
    let he = LocaleFormats::new("he");
    assert_eq!(he.list(&["א", "שלום"]), "א ושלום");
    assert_eq!(he.list(&["א", "hello"]), "א ו\u{2011}hello");
    assert_eq!(he.list(&["א", "123"]), "א ו\u{2011}123");

    // Trailing suffix patterns (mi, mn, ti)
    assert_eq!(LocaleFormats::new("mi").list_or(&["a", "b"]), "a, b rānei");
    assert_eq!(LocaleFormats::new("mn").list_or(&["a", "b"]), "a эсвэл b");
    assert_eq!(LocaleFormats::new("mn").list_or(&["a", "b", "c"]), "a, b, c зэргийн аль нэг");
    assert_eq!(LocaleFormats::new("ti").list(&["a", "b"]), "aን bን");

    // Root table consistency
    assert_eq!(Resolved::for_locale(&LocaleId::UND).list_and(["a", "b"].into_iter()), Resolved::ROOT.list_and(["a", "b"].into_iter()));
}
#[test]
fn decimal_sign_rounding_modes_magnitudes_and_scale_bounds() {
    use crate::{FloatPrecision, Sign};

    let mut d = Decimal::try_from_f64(-12.345, FloatPrecision::RoundTrip).unwrap();
    assert_eq!(d.sign(), Sign::Negative);
    assert_eq!(d.absolute().to_string(), "12.345");
    assert_eq!(d.absolute().sign(), Sign::None);
    d.set_sign(Sign::Positive);
    assert_eq!(d.to_string(), "+12.345");
    assert_eq!(d.sign(), Sign::Positive);
    d.set_sign(Sign::None);
    assert_eq!(d.to_string(), "12.345");

    // round / trunc / ceil / floor across signs and positive positions
    for (input, pos, r, t, c, f) in [
        ("1.2", 0, "1", "1", "2", "1"),
        ("1.5", 0, "2", "1", "2", "1"),
        ("-1.2", 0, "-1", "-1", "-1", "-2"),
        ("-1.5", 0, "-2", "-1", "-1", "-2"),
        ("-1.0", 0, "-1", "-1", "-1", "-1"),
        ("-0.2", 0, "-0", "-0", "-0", "-1"),
        ("0.5", 1, "0", "0", "10", "0"),
        ("-0.5", 1, "-0", "-0", "-0", "-10"),
        ("4", 2, "0", "0", "100", "0"),
        ("-4", 2, "-0", "-0", "-0", "-100"),
    ] {
        let (mut dr, mut dt, mut dc, mut df) = (dec(input), dec(input), dec(input), dec(input));
        dr.round(pos);
        dt.trunc(pos);
        dc.ceil(pos);
        df.floor(pos);
        assert_eq!(dr.to_string(), r, "round({input}, {pos})");
        assert_eq!(dt.to_string(), t, "trunc({input}, {pos})");
        assert_eq!(dc.to_string(), c, "ceil({input}, {pos})");
        assert_eq!(df.to_string(), f, "floor({input}, {pos})");
    }

    // nonzero_magnitude_start / end
    assert_eq!((dec("012.340").nonzero_magnitude_start(), dec("012.340").nonzero_magnitude_end()), (1, -2));
    assert_eq!((dec("0.0050").nonzero_magnitude_start(), dec("0.0050").nonzero_magnitude_end()), (-3, -3));
    assert_eq!((dec("500").nonzero_magnitude_start(), dec("500").nonzero_magnitude_end()), (2, 2));
    assert_eq!((dec("0").nonzero_magnitude_start(), dec("0").nonzero_magnitude_end()), (0, 0));

    // Repeated multiply_pow10(i16::MIN) exceeds u16::MAX exactly without dropping, then clamps
    let mut big = Decimal::from(1);
    big.multiply_pow10(i16::MIN);
    big.multiply_pow10(i16::MIN);
    let s2 = big.to_string();
    assert_eq!(s2.len() - 2, 65_536); // "0." + 65,536 fractional digits
    assert!(s2.ends_with('1'));

    // Exceeding MAX_SCALE clamps explicitly to MAX_SCALE (131,072) fractional digits
    big.multiply_pow10(i16::MIN);
    big.multiply_pow10(i16::MIN);
    assert_eq!(big.to_string().len() - 2, 131_072);
    big.multiply_pow10(i16::MIN);
    assert_eq!(big.to_string().len() - 2, 131_072);

    // checked_multiply_pow10 returns false without mutating when out of bounds
    let mut checked = dec("1.5");
    assert!(!checked.checked_multiply_pow10(i32::MIN));
    assert!(!checked.checked_multiply_pow10(i32::MAX));
    assert_eq!(checked.to_string(), "1.5");
    assert!(checked.checked_multiply_pow10(-2));
    assert_eq!(checked.to_string(), "0.015");
}

#[test]
fn extended_likely_subtags_and_language_first_plural_fallback() {
    use PluralCategory::*;
    use crate::negotiate;

    // Full CLDR likelySubtags (Chakma, Atikamekw, etc.)
    assert_eq!(negotiate(["ccp"], &["ccp-Cakm-BD"]), Some(0));
    assert_eq!(negotiate(["ccp-Cakm-BD"], &["ccp"]), Some(0));
    assert_eq!(negotiate(["atj"], &["atj-Latn-CA"]), Some(0));
    assert_eq!(negotiate(["hak-TW"], &["hak-Hant-TW"]), Some(0));

    // Non-default script locales fall back to their base language for plurals (not `und`)
    for loc in ["sr-Latn", "sr-ME", "bs-Cyrl"] {
        let f = LocaleFormats::new(loc);
        assert_eq!(f.plural(1), One, "{loc} plural(1)");
        assert_eq!(f.plural(2), Few, "{loc} plural(2)");
        assert_eq!(f.plural(5), Other, "{loc} plural(5)");
    }
    assert_eq!(LocaleFormats::new("az-Arab").plural(1), One);
    assert_eq!(LocaleFormats::new("az-Arab").plural(2), Other);
    assert_eq!(LocaleFormats::new("uz-Arab").plural(1), One);
    assert_eq!(LocaleFormats::new("pa-PK").plural(0), One);
    assert_eq!(LocaleFormats::new("hi-Latn").plural(0), One);
    assert_eq!(LocaleFormats::new("uk-Latn").ordinal(3), Few);

    // Lists still respect script inheritance (`sr-ME` -> `sr-Latn`, Latin `i` not Cyrillic `и`)
    assert_eq!(LocaleFormats::new("sr-ME").list(&["a", "b"]), "a i b");
}

#[test]
fn strict_unicode_ext_validation_and_numsys_aware_symbols() {
    use crate::DecimalSymbols;

    // RFC 6067 key = [a-z0-9][a-z]: reject numeric second char
    assert!(parse_maximized_tag("en-u-12").is_none());
    assert!(parse_maximized_tag("en-u-a1").is_none());
    assert!(parse_maximized_tag("en-u-ca-gregory-12").is_none());
    assert!(parse_maximized_tag("en-u-1a").is_some());

    // Multi-subtag `-u-nu-*` sequence is ignored (valid syntax, no numsys override)
    assert!(parse_maximized_tag("ar-EG-u-nu-latn-foobar").is_some());
    assert_eq!(LocaleId::parse_or_und("ar-EG-u-nu-latn-foobar").numsys(), None);
    assert_eq!(LocaleFormats::new("ar-EG-u-nu-latn-foobar").integer(1_234), "١٬٢٣٤");
    assert_eq!(LocaleId::parse_or_und("en-u-nu-latn-foobar-nu-thai").numsys(), None);
    assert_eq!(LocaleId::parse_or_und("en-u-nu-thai-t-en").numsys(), Some("thai"));

    // Numbering-system-aware symbols when `-u-nu-arab` / `-u-nu-arabext` overrides default
    let en_arab = LocaleFormats::new("en-u-nu-arab");
    assert_eq!(en_arab.decimal(-1_234.5, 2), "\u{061C}-١٬٢٣٤٫٥");
    assert_eq!(en_arab.decimal_symbols(), DecimalSymbols::new('\u{066B}', Some('\u{066C}')));
    assert_eq!(LocaleFormats::new("de-u-nu-arab").decimal(-1_234.5, 2), "\u{061C}-١٬٢٣٤٫٥");
    assert_eq!(
        LocaleFormats::new("en-u-nu-arabext").decimal(-1_234.5, 2),
        "\u{200E}-\u{200E}۱٬۲۳۴٫۵"
    );
    // Preserves locale-specific `fa` and `de` symbols when explicit numsys matches locale default
    assert_eq!(LocaleFormats::new("fa-u-nu-arabext").decimal(-1_234.5, 2), "\u{200E}\u{2212}۱٬۲۳۴٫۵");
    assert_eq!(LocaleFormats::new("fa-u-nu-latn").decimal(-1_234.5, 2), "\u{200E}\u{2212}1,234.5");
    assert_eq!(LocaleFormats::new("de-u-nu-latn").decimal(-1_234.5, 2), "-1.234,5");
}