//! Unit tests for RFC 3492 Punycode, UTS #46 tables, Bidi, ContextJ, and strict DNS length checks.

use alloc::string::String;

use super::punycode;
use super::tables::{JOINING_RANGES, MAP_POOL, UTS46_KEYS, UTS46_VALS};
use super::{JoiningType, Mapping, domain_to_ascii, has_ace_prefix, joining_type, lookup_mapping};
use crate::error::ParseError;

#[test]
fn punycode_rfc3492_round_trips() {
    let vectors = [
        ("bücher", "bcher-kva"),
        ("é", "9ca"),
        ("faß", "fa-hia"),
        ("βόλος", "nxasmm1c"),
        ("مثال", "mgbh0fb"),
        ("إختبار", "kgbechtv"),
        ("пример", "e1afmkfd"),
        ("рф", "p1ai"),
        ("例え", "r8jz45g"),
        ("☃", "n3h"),
        ("😀", "e28h"),
        ("-> $1.00 <-", "-> $1.00 <--"),
        ("-é", "--bga"),
        ("a\u{00E9}b\u{00FC}c", "abc-bma0h"),
    ];
    for (plain, expected) in vectors {
        let mut encoded = String::new();
        punycode::encode_into(plain, &mut encoded).unwrap();
        assert_eq!(encoded, expected, "encode({plain:?})");
        let decoded = punycode::decode(&encoded).unwrap();
        assert_eq!(decoded, plain, "decode({encoded:?})");
    }
    assert_eq!(punycode::decode(""), Ok(String::new()));
}

#[test]
fn punycode_rejects_overflow_truncation_and_invalid_scalars() {
    // Non-canonical leading delimiter with zero basic code points.
    assert!(punycode::decode("-").is_err());
    assert!(punycode::decode("-9ca").is_err());
    // Truncated variable-length integer.
    assert!(punycode::decode("9").is_err());
    assert!(punycode::decode("9c").is_err());
    assert!(punycode::decode("bcher-kv").is_err());
    // Invalid base-36 digit in extended part.
    assert!(punycode::decode("bcher-kv!").is_err());
    assert!(punycode::decode("a_b").is_err());
    // Non-ASCII byte in basic or extended part.
    assert!(punycode::decode("é-9ca").is_err());
    assert!(punycode::decode("é").is_err());
    // Overflow in `i`, `w`, or `n` (> U+10FFFF).
    assert!(punycode::decode("99999999999999999999").is_err());
    assert!(punycode::decode("zzzzzzzzzzzzzzzzzzzz").is_err());
    assert!(punycode::decode("99999999a").is_err());
    assert!(punycode::decode("000000000000000000000000000000a").is_err());
    // Surrogate code points (U+D800 = "ib9b", U+DFFF = "zy0c") and U+110000 ("en32g") are rejected.
    assert!(punycode::decode("ib9b").is_err());
    assert!(punycode::decode("zy0c").is_err());
    assert!(punycode::decode("en32g").is_err());
    // Max valid Unicode scalar U+10FFFF round-trips cleanly.
    let mut max_enc = String::new();
    punycode::encode_into("\u{10FFFF}", &mut max_enc).unwrap();
    assert_eq!(punycode::decode(&max_enc).unwrap(), "\u{10FFFF}");
    assert!(punycode::decode("99999a").is_err());
    // `encode_into` overflow: (0x10FFFF - 0x80) * (h + 1) > u32::MAX when h >= 3856.
    let mut huge = "a".repeat(4000);
    huge.push('\u{10FFFF}');
    let mut out = String::new();
    assert!(punycode::encode_into(&huge, &mut out).is_err());
}

#[test]
fn table_invariants_and_spot_checks() {
    assert_eq!(UTS46_KEYS.len(), UTS46_VALS.len());
    assert_eq!(UTS46_KEYS[0] & 0x001F_FFFF, 0x80);
    for pair in UTS46_KEYS.windows(2) {
        assert!((pair[0] & 0x001F_FFFF) < (pair[1] & 0x001F_FFFF));
    }
    for pair in JOINING_RANGES.windows(2) {
        let lo0 = pair[0] & 0x001F_FFFF;
        let hi0 = lo0 + ((pair[0] >> 21) & 0xFF);
        let lo1 = pair[1] & 0x001F_FFFF;
        assert!(hi0 < lo1);
    }
    assert!(core::str::from_utf8(&MAP_POOL).is_ok());

    assert_eq!(lookup_mapping('A'), Mapping::Char('a'));
    assert_eq!(lookup_mapping('a'), Mapping::Valid);
    assert_eq!(lookup_mapping('\u{0080}'), Mapping::Disallowed);
    assert_eq!(lookup_mapping('\u{00AD}'), Mapping::Ignored);
    assert_eq!(lookup_mapping('\u{FEFF}'), Mapping::Ignored);
    assert_eq!(lookup_mapping('ß'), Mapping::Valid);
    assert_eq!(lookup_mapping('ẞ'), Mapping::Char('ß'));
    assert_eq!(lookup_mapping('ς'), Mapping::Valid);
    assert_eq!(lookup_mapping('Σ'), Mapping::Char('σ'));
    assert_eq!(lookup_mapping('\u{200C}'), Mapping::Valid);
    assert_eq!(lookup_mapping('\u{200D}'), Mapping::Valid);
    assert_eq!(lookup_mapping('\u{3002}'), Mapping::Char('.'));
    assert_eq!(lookup_mapping('\u{FF58}'), Mapping::Char('x'));
    assert_eq!(lookup_mapping('\u{FF0F}'), Mapping::Char('/'));
    assert_eq!(lookup_mapping('\u{FB00}'), Mapping::Str("ff"));
    assert_eq!(lookup_mapping('\u{FFFD}'), Mapping::Disallowed);
    // Unicode 18.0.0 newly assigned CJK Extension J scalar.
    assert_eq!(lookup_mapping('\u{3D000}'), Mapping::Valid);
    assert_eq!(lookup_mapping('\u{3FC40}'), Mapping::Disallowed);

    assert_eq!(joining_type('\u{200C}'), JoiningType::NonJoining);
    assert_eq!(joining_type('\u{200D}'), JoiningType::JoinCausing);
    assert_eq!(joining_type('\u{0628}'), JoiningType::DualJoining);
    assert_eq!(joining_type('\u{0627}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{A872}'), JoiningType::LeftJoining);
    assert_eq!(joining_type('\u{064E}'), JoiningType::Transparent);
    assert_eq!(joining_type('a'), JoiningType::NonJoining);
}

#[test]
fn ace_prefix_detection() {
    assert!(has_ace_prefix(b"xn--"));
    assert!(has_ace_prefix(b"XN--9ca.example"));
    assert!(has_ace_prefix(b"a.Xn--9ca.example"));
    assert!(has_ace_prefix(b"a.b.xN--c"));
    assert!(!has_ace_prefix(b""));
    assert!(!has_ace_prefix(b"xn-"));
    assert!(!has_ace_prefix(b"axn--b.example"));
    assert!(!has_ace_prefix(b"example.com"));
    assert!(!has_ace_prefix(b"a--b.example"));
}

#[test]
fn strict_dns_length_and_std3_rules() {
    let label_63 = "a".repeat(63);
    let label_64 = "a".repeat(64);
    assert!(domain_to_ascii(&alloc::format!("{label_63}.com"), true).is_ok());
    assert_eq!(
        domain_to_ascii(&alloc::format!("{label_64}.com"), true),
        Err(ParseError::IdnaError)
    );
    // Non-strict WHATWG host parsing keeps VerifyDnsLength = false.
    assert!(domain_to_ascii(&alloc::format!("{label_64}.com"), false).is_ok());

    // 253 bytes total (63 + 1 + 63 + 1 + 63 + 1 + 61 = 253) succeeds, with or without root dot.
    let d253 = alloc::format!("{label_63}.{label_63}.{label_63}.{}", "a".repeat(61));
    assert_eq!(d253.len(), 253);
    assert!(domain_to_ascii(&d253, true).is_ok());
    assert!(domain_to_ascii(&alloc::format!("{d253}."), true).is_ok());
    let d254 = alloc::format!("{label_63}.{label_63}.{label_63}.{}", "a".repeat(62));
    assert_eq!(d254.len(), 254);
    assert_eq!(domain_to_ascii(&d254, true), Err(ParseError::IdnaError));

    // Punycode expansion pushing a label past 63 bytes fails when strict.
    let long_u = alloc::format!("{}.com", "ü".repeat(60));
    assert_eq!(domain_to_ascii(&long_u, true), Err(ParseError::IdnaError));
    assert!(domain_to_ascii(&long_u, false).is_ok());

    // Empty labels and root-only fail when strict.
    assert_eq!(domain_to_ascii("a..b", true), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii(".", true), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii(".example", true), Err(ParseError::IdnaError));

    // STD3 ASCII rules reject `_` when strict, allow when non-strict.
    assert_eq!(domain_to_ascii("a_b.example", true), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii("a_b.example", false).as_deref(), Ok("a_b.example"));
}

#[test]
fn bidi_and_contextj_rules() {
    // Valid RTL domains (including trailing dot and EN-only or AN-only digits).
    assert_eq!(
        domain_to_ascii("مثال.إختبار", false).as_deref(),
        Ok("xn--mgbh0fb.xn--kgbechtv")
    );
    assert_eq!(
        domain_to_ascii("مثال.إختبار.", false).as_deref(),
        Ok("xn--mgbh0fb.xn--kgbechtv.")
    );
    assert_eq!(domain_to_ascii("ب1.com", false).as_deref(), Ok("xn--1-0mc.com"));
    assert!(domain_to_ascii("ب\u{0661}.com", false).is_ok());
    // Trailing NSM after RTL letter is valid (Rule 3).
    assert!(domain_to_ascii("ب\u{064E}.com", false).is_ok());

    // Invalid Bidi labels.
    assert_eq!(domain_to_ascii("aب.com", false), Err(ParseError::IdnaError)); // LTR + AL (Rule 5)
    assert_eq!(domain_to_ascii("بa.com", false), Err(ParseError::IdnaError)); // RTL + L (Rule 2)
    assert_eq!(domain_to_ascii("1ب.com", false), Err(ParseError::IdnaError)); // starts with EN (Rule 1)
    assert_eq!(domain_to_ascii("ب1\u{0661}.com", false), Err(ParseError::IdnaError)); // EN + AN (Rule 4)
    assert_eq!(domain_to_ascii("ب-.com", false), Err(ParseError::IdnaError)); // RTL ends with ES (Rule 3)
    assert_eq!(domain_to_ascii("ب.1a", false), Err(ParseError::IdnaError)); // sibling ASCII label starts with EN (Rule 1)
    assert_eq!(domain_to_ascii("ب.a-", false), Err(ParseError::IdnaError)); // sibling ASCII label ends with ES (Rule 6)
    // Same Bidi violation via pre-encoded A-label.
    assert_eq!(domain_to_ascii("xn--1-0mc.1a", false), Err(ParseError::IdnaError));

    // ContextJ: ZWNJ (U+200C) and ZWJ (U+200D).
    assert_eq!(domain_to_ascii("a\u{200C}b.com", false), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii("a\u{200D}b.com", false), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii("\u{200C}a.com", false), Err(ParseError::IdnaError));
    assert_eq!(domain_to_ascii("\u{200D}a.com", false), Err(ParseError::IdnaError));
    // ZWNJ between DualJoining Arabic letters (and with Transparent marks).
    assert_eq!(
        domain_to_ascii("\u{0628}\u{200C}\u{0628}.com", false).as_deref(),
        Ok("xn--ngba799q.com")
    );
    assert!(domain_to_ascii("\u{0628}\u{064E}\u{200C}\u{064E}\u{0627}.com", false).is_ok());
    // Alef is RightJoining (not L/D), so ZWNJ after Alef fails.
    assert_eq!(
        domain_to_ascii("\u{0627}\u{200C}\u{0628}.com", false),
        Err(ParseError::IdnaError)
    );
    // ZWJ and ZWNJ immediately after Virama (CCC = 9) succeed.
    assert_eq!(
        domain_to_ascii("\u{0915}\u{094D}\u{200D}\u{0915}.com", false).as_deref(),
        Ok("xn--11ba1o090g.com")
    );
    assert!(domain_to_ascii("\u{0915}\u{094D}\u{200C}\u{0915}.com", false).is_ok());
    // Pre-encoded A-label carrying an invalid ZWNJ (`a\u{200C}b` = `xn--ab-j1t`) is rejected.
    assert_eq!(domain_to_ascii("xn--ab-j1t.com", false), Err(ParseError::IdnaError));
}
