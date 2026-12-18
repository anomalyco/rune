//! RFC 8259 conformance, adversarial nesting, tape reuse, and round-trip tests.

#![forbid(unsafe_code)]

use rune_json::{
    DEFAULT_MAX_DEPTH, JsonErrorKind, JsonWriter, Kind, Node, ParseOptions, Tape, Value,
    node_to_string, node_to_string_pretty, parse, parse_into, parse_into_with, parse_owned,
    parse_owned_with, parse_with, to_string, to_string_pretty, to_vec, to_vec_pretty,
};

const FIXTURE_EXPRESSIVE_PRESS: &str = include_str!("../../rune/examples/expressive_press.json");
const FIXTURE_MENU: &str = include_str!("../../../scripts/menu.json");
const FIXTURE_A11Y_BUTTONS: &str = include_str!("../../rune-kit/tests/a11y/golden/buttons.json");

#[test]
fn primitives_and_rfc_whitespace() {
    let doc = parse(" \t\r\n null \r\n\t ").unwrap();
    assert!(doc.root().is_null());
    assert_eq!(doc.root().kind(), Kind::Null);
    assert_eq!(doc.root().as_bool(), None);
    assert_eq!(doc.root().as_i64(), None);
    assert_eq!(doc.root().as_u64(), None);
    assert_eq!(doc.root().as_f64(), None);
    assert_eq!(doc.root().as_str(), None);
    assert_eq!(doc.root().len(), 0);
    assert!(doc.root().is_empty());

    assert_eq!(parse("true").unwrap().root().as_bool(), Some(true));
    assert_eq!(parse("false").unwrap().root().as_bool(), Some(false));
    assert_eq!(parse("\"hello\"").unwrap().root().as_str(), Some("hello"));
    assert_eq!(parse("\"\"").unwrap().root().as_str(), Some(""));

    // Non-RFC 8259 whitespace and UTF-8 BOM must be rejected.
    for bad in [
        "\x0b1",
        "\x0c1",
        "\u{00a0}1",
        "\u{feff}1",
        "1\x0b",
        "1\u{00a0}",
    ] {
        assert!(parse(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn numbers_exact_boundaries_and_signed_zero() {
    let n = parse("0").unwrap();
    assert_eq!(n.root().kind(), Kind::Int);
    assert_eq!(n.root().as_i64(), Some(0));
    assert_eq!(n.root().as_u64(), Some(0));
    assert_eq!(n.root().as_f64(), Some(0.0));

    // -0, -0.0, and -0e0 preserve negative zero sign as Float.
    for neg_zero in ["-0", "-0.0", "-0e0", "-0.000", "-1e-400"] {
        let doc = parse(neg_zero).unwrap();
        assert_eq!(doc.root().kind(), Kind::Float, "{neg_zero}");
        let v = doc.root().as_f64().unwrap();
        assert_eq!(v, 0.0);
        assert!(v.is_sign_negative(), "{neg_zero} lost negative sign");
        assert_eq!(doc.root().as_i64(), None);
        assert_eq!(doc.root().as_u64(), None);
    }

    let min_i64 = parse("-9223372036854775808").unwrap();
    assert_eq!(min_i64.root().kind(), Kind::Int);
    assert_eq!(min_i64.root().as_i64(), Some(i64::MIN));
    assert_eq!(min_i64.root().as_u64(), None);

    let max_i64 = parse("9223372036854775807").unwrap();
    assert_eq!(max_i64.root().kind(), Kind::Int);
    assert_eq!(max_i64.root().as_i64(), Some(i64::MAX));
    assert_eq!(max_i64.root().as_u64(), Some(i64::MAX as u64));

    let just_above_i64 = parse("9223372036854775808").unwrap();
    assert_eq!(just_above_i64.root().kind(), Kind::Uint);
    assert_eq!(just_above_i64.root().as_i64(), None);
    assert_eq!(just_above_i64.root().as_u64(), Some(i64::MAX as u64 + 1));

    let max_u64 = parse("18446744073709551615").unwrap();
    assert_eq!(max_u64.root().kind(), Kind::Uint);
    assert_eq!(max_u64.root().as_i64(), None);
    assert_eq!(max_u64.root().as_u64(), Some(u64::MAX));

    // Integers beyond i64::MIN / u64::MAX widen to finite f64.
    let below_i64 = parse("-9223372036854775809").unwrap();
    assert_eq!(below_i64.root().kind(), Kind::Float);
    assert!(below_i64.root().as_f64().unwrap().is_finite());

    let above_u64 = parse("18446744073709551616").unwrap();
    assert_eq!(above_u64.root().kind(), Kind::Float);
    assert!(above_u64.root().as_f64().unwrap().is_finite());

    // Scientific notation and exponent leading zeros.
    assert_eq!(parse("1e0").unwrap().root().kind(), Kind::Float);
    assert_eq!(parse("1e-00").unwrap().root().as_f64(), Some(1.0));
    assert_eq!(parse("0E+00").unwrap().root().as_f64(), Some(0.0));
    assert_eq!(parse("2.5e3").unwrap().root().as_f64(), Some(2500.0));
    assert_eq!(
        parse("1.7976931348623157e308").unwrap().root().as_f64(),
        Some(f64::MAX)
    );
    assert_eq!(parse("5e-324").unwrap().root().as_f64(), Some(5e-324));
    assert_eq!(parse("1e-400").unwrap().root().as_f64(), Some(0.0));

    // Overflow to infinity rejected.
    for huge in ["1e309", "-1e309", "1e999999", "-9e500"] {
        let err = parse(huge).unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::NumberOutOfRange, "{huge}");
    }
}

#[test]
fn invalid_numbers_and_literals_rejected() {
    for bad in [
        "+0",
        "+1",
        "00",
        "01",
        "-00",
        "-01",
        "-",
        "-a",
        ".5",
        "-.5",
        "1.",
        "0.",
        "-1.",
        "1.e5",
        "1e",
        "1E",
        "1e+",
        "1e-",
        "0x10",
        "1_000",
        "1.2.3",
        "NaN",
        "Infinity",
        "-Infinity",
        "True",
        "FALSE",
        "NULL",
        "undefined",
        "tru",
        "trux",
        "nul",
        "fals",
    ] {
        assert!(parse(bad).is_err(), "expected error for {bad:?}");
    }
}

#[test]
fn strings_zero_copy_escapes_and_surrogates() {
    let input = r#"{"plain":"hello world","utf8":"日本語🚀","empty":""}"#;
    let doc = parse(input).unwrap();
    assert_eq!(doc.tape().arena_len(), 0);
    let root = doc.root();
    let plain = root.get("plain").unwrap();
    assert!(plain.is_borrowed_str());
    let s = plain.as_str().unwrap();
    assert_eq!(s, "hello world");
    let base = input.as_ptr() as usize;
    let end = base + input.len();
    assert!(base <= s.as_ptr() as usize && s.as_ptr() as usize + s.len() <= end);

    let utf8 = root.get("utf8").unwrap();
    assert!(utf8.is_borrowed_str());
    assert_eq!(utf8.as_str(), Some("日本語🚀"));
    assert_eq!(root.get("empty").unwrap().as_str(), Some(""));

    // All single-character escapes plus \uXXXX and UTF-16 surrogate pairs.
    let escaped = r#"["\"","\\","\/","\b","\f","\n","\r","\t","\u0000","\u0041","\u00e9","\uD83D\uDE00","\uD834\uDD1E","a\nb\tc"]"#;
    let doc = parse(escaped).unwrap();
    assert!(doc.tape().arena_len() > 0);
    let items: Vec<&str> = doc
        .root()
        .iter_array()
        .unwrap()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert_eq!(
        items,
        vec![
            "\"", "\\", "/", "\x08", "\x0c", "\n", "\r", "\t", "\0", "A", "é", "😀", "𝄞",
            "a\nb\tc",
        ]
    );
    assert!(!doc.root().index(0).unwrap().is_borrowed_str());

    // Raw DEL (0x7F) is permitted unescaped by RFC 8259.
    let del = "\"a\x7fb\"";
    assert_eq!(parse(del).unwrap().root().as_str(), Some("a\x7fb"));
}

#[test]
fn invalid_strings_control_chars_and_lone_surrogates() {
    for code in 0x00u8..=0x1f {
        let s = format!("\"a{}b\"", code as char);
        let err = parse(&s).unwrap_err();
        assert_eq!(
            err.kind,
            JsonErrorKind::UnescapedControlChar,
            "0x{code:02x}"
        );

        // Also after an escape so the escaped path checks control chars too.
        let s2 = format!("\"\\n{}b\"", code as char);
        let err2 = parse(&s2).unwrap_err();
        assert_eq!(
            err2.kind,
            JsonErrorKind::UnescapedControlChar,
            "escaped 0x{code:02x}"
        );
    }

    for bad in [
        "\"",
        "\"abc",
        "\"abc\\",
        "\"abc\\\"",
        "\"abc\\n",
        "\"\\u123",
        "\"\\uD83D\\uDC0",
    ] {
        assert_eq!(
            parse(bad).unwrap_err().kind,
            JsonErrorKind::UnterminatedString,
            "{bad:?}"
        );
    }

    for bad in [
        r#""\'""#,
        r#""\a""#,
        r#""\v""#,
        r#""\x41""#,
        r#""\0""#,
        r#""\1""#,
    ] {
        assert_eq!(
            parse(bad).unwrap_err().kind,
            JsonErrorKind::InvalidEscape,
            "{bad:?}"
        );
    }

    for bad in [
        r#""\u""#,
        r#""\u1""#,
        r#""\u12""#,
        r#""\u123""#,
        r#""\u123g""#,
        r#""\u-001""#,
        r#""\uD83D\u123g""#,
    ] {
        assert_eq!(
            parse(bad).unwrap_err().kind,
            JsonErrorKind::InvalidUnicodeEscape,
            "{bad:?}"
        );
    }

    for bad in [
        r#""\uD800""#,
        r#""\uDBFF""#,
        r#""\uD83Dabc""#,
        r#""\uD83D\u0041""#,
        r#""\uD83D\uD83D""#,
        r#""\uD83D\n""#,
        r#""\uDC00""#,
        r#""\uDFFF""#,
        r#""\uDE00\uD83D""#,
    ] {
        assert_eq!(
            parse(bad).unwrap_err().kind,
            JsonErrorKind::LoneSurrogate,
            "{bad:?}"
        );
    }
}

#[test]
fn structural_errors_and_line_col_tracking() {
    for bad in [
        "",
        "   \n\t\r  ",
        "1 2",
        "{} []",
        "\"a\"x",
        "[",
        "{",
        "]",
        "}",
        "[}",
        "{]",
        "[[}]",
        "[1,]",
        "[1,,2]",
        "[,1]",
        "[,]",
        "[1 2]",
        r#"{"a":1,}"#,
        r#"{"a":1,,"b":2}"#,
        r#"{,"a":1}"#,
        r#"{,}"#,
        r#"{"a"}"#,
        r#"{"a" 1}"#,
        r#"{"a":}"#,
        r#"{"a"::1}"#,
        r#"{1:2}"#,
        r#"{true:2}"#,
        r#"{null:2}"#,
        r#"{a:2}"#,
        r#"{"a":1 "b":2}"#,
    ] {
        assert!(parse(bad).is_err(), "expected error for {bad:?}");
    }

    let trailing = parse("true false").unwrap_err();
    assert_eq!(trailing.kind, JsonErrorKind::TrailingCharacters);
    assert_eq!((trailing.offset, trailing.line, trailing.col), (5, 1, 6));

    // UTF-8 multi-byte prefix on line 2: "  \"é\": !}"
    // byte offsets: "{\n" (2), "  \"" (3), "é" (2), "\": " (3) -> '!' at byte 10, col 8.
    let multi = "{\n  \"é\": !}";
    let err = parse(multi).unwrap_err();
    assert_eq!(err.kind, JsonErrorKind::ExpectedValue);
    assert_eq!(err.line, 2);
    assert_eq!(err.col, 8);
    assert_eq!(err.offset, 10);
}

#[test]
fn nesting_depth_and_adversarial_100k() {
    assert_eq!(DEFAULT_MAX_DEPTH, 128);

    // max_depth = 0 permits scalars only.
    let zero = ParseOptions::new().max_depth(0);
    assert!(parse_with("42", zero).is_ok());
    assert_eq!(
        parse_with("[]", zero).unwrap_err().kind,
        JsonErrorKind::MaxDepthExceeded
    );
    assert_eq!(
        parse_with("{}", zero).unwrap_err().kind,
        JsonErrorKind::MaxDepthExceeded
    );

    // 128 accepted, 129 rejected (arrays and objects).
    let arr_128 = format!("{}{}", "[".repeat(128), "]".repeat(128));
    assert!(parse(&arr_128).is_ok());
    let arr_129 = format!("{}{}", "[".repeat(129), "]".repeat(129));
    let err = parse(&arr_129).unwrap_err();
    assert_eq!(err.kind, JsonErrorKind::MaxDepthExceeded);
    assert_eq!(err.offset, 128);
    assert_eq!(err.col, 129);

    let obj_128 = format!("{}0{}", r#"{"a":"#.repeat(128), "}".repeat(128));
    assert!(parse(&obj_128).is_ok());
    let obj_129 = format!("{}0{}", r#"{"a":"#.repeat(129), "}".repeat(129));
    assert_eq!(
        parse(&obj_129).unwrap_err().kind,
        JsonErrorKind::MaxDepthExceeded
    );

    // 100k-deep adversarial nesting rejected without stack overflow.
    let deep_arr = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    assert_eq!(
        parse(&deep_arr).unwrap_err().kind,
        JsonErrorKind::MaxDepthExceeded
    );
    let deep_obj = format!("{}0{}", r#"{"a":"#.repeat(100_000), "}".repeat(100_000));
    assert_eq!(
        parse(&deep_obj).unwrap_err().kind,
        JsonErrorKind::MaxDepthExceeded
    );

    // Iterative parser + flat Tape can also parse and drop 100k depth when allowed.
    let doc = parse_with(&deep_arr, ParseOptions::new().max_depth(100_000)).unwrap();
    assert_eq!(doc.root().len(), 1);
    drop(doc);
}

#[test]
fn duplicate_key_modes() {
    let dup = r#"{"a": 1, "b": 2, "a": 3}"#;
    let doc = parse(dup).unwrap();
    assert_eq!(doc.root().len(), 3);
    assert_eq!(doc.root().get("a").and_then(Node::as_i64), Some(3));
    let pairs: Vec<(&str, i64)> = doc
        .root()
        .iter_object()
        .unwrap()
        .map(|(k, v)| (k, v.as_i64().unwrap()))
        .collect();
    assert_eq!(pairs, vec![("a", 1), ("b", 2), ("a", 3)]);

    let val = parse_owned(dup).unwrap();
    assert_eq!(val.get("a").and_then(Value::as_i64), Some(3));

    let strict = ParseOptions::new().reject_duplicate_keys(true);
    let err = parse_with(dup, strict).unwrap_err();
    assert_eq!(err.kind, JsonErrorKind::DuplicateKey);
    assert_eq!(err.offset, 17);

    // Escaped equivalents and surrogate pairs count as identical decoded keys.
    assert_eq!(
        parse_with(r#"{"a": 1, "\u0061": 2}"#, strict)
            .unwrap_err()
            .kind,
        JsonErrorKind::DuplicateKey
    );
    assert_eq!(
        parse_with("{\"😀\": 1, \"\\uD83D\\uDE00\": 2}", strict)
            .unwrap_err()
            .kind,
        JsonErrorKind::DuplicateKey
    );

    // Nested duplicate rejected, outer/inner and sibling duplicates allowed.
    assert_eq!(
        parse_with(r#"{"x": {"k": 1, "k": 2}}"#, strict)
            .unwrap_err()
            .kind,
        JsonErrorKind::DuplicateKey
    );
    assert!(parse_with(r#"{"a": {"a": 1}}"#, strict).is_ok());
    assert!(parse_with(r#"[{"a": 1}, {"a": 2}]"#, strict).is_ok());

    // Large object (> 32 keys) exercises the O(k log k) sort-based checker.
    let mut distinct = String::from("{");
    for i in 0..64 {
        if i > 0 {
            distinct.push(',');
        }
        distinct.push_str(&format!("\"k{i}\":{i}"));
    }
    distinct.push('}');
    let doc = parse_with(&distinct, strict).unwrap();
    assert_eq!(doc.root().get("k63").and_then(Node::as_i64), Some(63));

    // Insert two duplicates at indices 40 and 45; earliest duplicate offset is reported.
    let mut large_dup = String::from("{");
    let mut first_dup_offset = 0usize;
    for i in 0..64 {
        if i > 0 {
            large_dup.push(',');
        }
        let key = if i == 40 {
            first_dup_offset = large_dup.len();
            "k5".to_string()
        } else if i == 45 {
            "k2".to_string()
        } else {
            format!("k{i}")
        };
        large_dup.push_str(&format!("\"{key}\":{i}"));
    }
    large_dup.push('}');
    let err = parse_with(&large_dup, strict).unwrap_err();
    assert_eq!(err.kind, JsonErrorKind::DuplicateKey);
    assert_eq!(err.offset, first_dup_offset);

    // Nested large objects (> 32 keys each) isolate their key sets cleanly.
    let mut inner = String::from("{");
    for i in 0..40 {
        if i > 0 {
            inner.push(',');
        }
        inner.push_str(&format!("\"k{i}\":{i}"));
    }
    inner.push('}');
    let mut outer = String::from("{");
    for i in 0..40 {
        if i > 0 {
            outer.push(',');
        }
        if i == 20 {
            outer.push_str(&format!("\"k{i}\":{inner}"));
        } else {
            outer.push_str(&format!("\"k{i}\":{i}"));
        }
    }
    outer.push('}');
    assert!(parse_with(&outer, strict).is_ok());
}

#[test]
fn o1_skip_and_cursor_iterators() {
    let mut big = String::from(r#"{"skip":{"deep":[1,2,3,"x",{"nested":"#);
    big.push('[');
    for i in 0..500 {
        if i > 0 {
            big.push(',');
        }
        big.push_str(&i.to_string());
    }
    big.push_str(r#"]}]},"target":99}"#);

    let doc = parse(&big).unwrap();
    let root = doc.root();
    let mut iter = root.iter_object().unwrap();
    assert_eq!(iter.len(), 2);
    let (k0, v0) = iter.next().unwrap();
    assert_eq!(k0, "skip");
    assert_eq!(iter.len(), 1);
    let span0 = v0.tape_span();
    assert!(span0.len() > 1_000);
    let (k1, v1) = iter.next().unwrap();
    assert_eq!(k1, "target");
    assert_eq!(v1.as_i64(), Some(99));
    // Target key word starts immediately after skip's close word.
    assert_eq!(span0.end + 1, v1.tape_span().start);
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());

    assert_eq!(root.get("target").and_then(Node::as_i64), Some(99));

    let arr = parse(r#"[[1,2,[3,4]],{"a":5},"last"]"#).unwrap();
    let aiter = arr.root().iter_array().unwrap();
    assert_eq!(aiter.len(), 3);
    assert_eq!(arr.root().index(2).and_then(Node::as_str), Some("last"));
    assert!(arr.root().index(3).is_none());
    assert_eq!(aiter.count(), 3);
}

#[test]
fn tape_reuse_and_error_recovery() {
    let mut tape = Tape::with_capacity(64, 64);
    let first = r#"{"msg":"hello\nworld","id":1}"#;
    let r1 = parse_into(&mut tape, first).unwrap();
    assert_eq!(r1.get("msg").and_then(Node::as_str), Some("hello\nworld"));
    assert!(tape.arena_len() > 0);

    let word_cap = tape.word_capacity();
    let arena_cap = tape.arena_capacity();

    for i in 0..32 {
        let msg = format!(r#"{{"id":{i},"name":"item_{i}","ok":true}}"#);
        let root = parse_into_with(
            &mut tape,
            &msg,
            ParseOptions::new().reject_duplicate_keys(true),
        )
        .unwrap();
        assert_eq!(root.get("id").and_then(Node::as_i64), Some(i));
        assert!(root.get("name").unwrap().is_borrowed_str());
        assert_eq!(tape.arena_len(), 0);
        assert_eq!(tape.word_capacity(), word_cap);
        assert_eq!(tape.arena_capacity(), arena_cap);
    }

    // Failed parse clears tape completely.
    assert!(parse_into(&mut tape, r#"{"broken": "#).is_err());
    assert!(tape.is_empty());
    assert_eq!(tape.len(), 0);

    // Tape::parse / Tape::parse_with return a lifetime-bound Node directly.
    let ok = r#"{"a":1}"#;
    let root = tape.parse(ok).unwrap();
    assert!(format!("{root:?}").contains("Object"));
    assert_eq!(root.get("a").and_then(Node::as_i64), Some(1));

    let root_strict = tape
        .parse_with(ok, ParseOptions::new().reject_duplicate_keys(true))
        .unwrap();
    assert_eq!(root_strict.get("a").and_then(Node::as_i64), Some(1));

    tape.clear();
    tape.shrink_to_fit();
    let mut reused = parse(ok).unwrap().into_tape();
    assert_eq!(
        reused.parse(ok).unwrap().get("a").and_then(Node::as_i64),
        Some(1)
    );
}

#[test]
fn writer_compact_pretty_roundtrip_and_errors() {
    let mut value = Value::Object(vec![
        ("z".into(), Value::Null),
        ("a".into(), Value::Bool(true)),
        ("b".into(), Value::Bool(false)),
        ("i".into(), Value::Int(i64::MIN)),
        ("u".into(), Value::Uint(u64::MAX)),
        (
            "s".into(),
            Value::String("line1\nline2\t\"\\/\x00\x1f🚀".into()),
        ),
        ("empty_arr".into(), Value::Array(vec![])),
        ("empty_obj".into(), Value::Object(vec![])),
        (
            "arr".into(),
            Value::Array(vec![Value::Int(1), Value::Float(1.0), Value::Float(-0.0)]),
        ),
    ]);

    // Value helpers & insertion order.
    assert_eq!(value.len(), 9);
    assert_eq!(value.get("a").and_then(Value::as_bool), Some(true));
    if let Some(arr) = value.get_mut("arr") {
        assert_eq!(arr.index(0).and_then(Value::as_i64), Some(1));
    }

    let compact = to_string(&value).unwrap();
    assert_eq!(to_vec(&value).unwrap(), compact.as_bytes());
    assert!(compact.contains(r#"\u0000\u001f🚀"#));
    let reparsed = parse_owned(&compact).unwrap();
    assert_eq!(reparsed, value);
    // -0.0 sign survives round-trip.
    let neg_zero = reparsed
        .get("arr")
        .unwrap()
        .index(2)
        .unwrap()
        .as_f64()
        .unwrap();
    assert!(neg_zero.is_sign_negative());

    // Node direct serialization matches Value serialization.
    let doc = parse(&compact).unwrap();
    assert_eq!(node_to_string(doc.root()).unwrap(), compact);
    let pretty = to_string_pretty(&value).unwrap();
    assert_eq!(node_to_string_pretty(doc.root()).unwrap(), pretty);
    assert_eq!(to_vec_pretty(&value).unwrap(), pretty.as_bytes());
    assert!(pretty.contains("\"empty_arr\": []"));
    assert!(pretty.contains("\"empty_obj\": {}"));
    assert_eq!(parse_owned(&pretty).unwrap(), value);

    // Custom indentation and streaming into Vec<u8>.
    let mut bytes = Vec::new();
    let mut w = JsonWriter::with_indent(&mut bytes, "\t");
    w.begin_object().unwrap();
    w.field_str("k", "v").unwrap();
    w.field_i64("n", -42).unwrap();
    w.field_u64("u", 7).unwrap();
    w.field_bool("ok", true).unwrap();
    w.field_null("none").unwrap();
    w.field_f64("f", 2.0).unwrap();
    w.end_object().unwrap();
    w.finish().unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("{\n\t\"k\": \"v\","));
    assert!(text.contains("\t\"f\": 2.0\n}"));

    // Bit-exact float round-trip across the IEEE-754 range.
    let floats = [
        0.0_f64,
        -0.0,
        1.0,
        -1.0,
        0.5,
        0.1,
        1e-4,
        1e-5,
        1e19,
        1e20,
        1e21,
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        f64::EPSILON,
        5e-324,
        core::f64::consts::PI,
        -core::f64::consts::E,
    ];
    for &f in &floats {
        let s = to_string(&Value::Float(f)).unwrap();
        let parsed = parse(&s).unwrap();
        assert_eq!(parsed.root().kind(), Kind::Float, "{f} -> {s}");
        assert_eq!(
            parsed.root().as_f64().unwrap().to_bits(),
            f.to_bits(),
            "{f} -> {s}"
        );
    }

    // All RFC 8259 control characters U+0000..=U+001F round-trip cleanly.
    let all_ctrl: String = (0x00u8..=0x1f).map(|b| b as char).collect();
    let encoded_ctrl = to_string(&Value::from(all_ctrl.as_str())).unwrap();
    assert_eq!(
        parse_owned(&encoded_ctrl).unwrap().as_str(),
        Some(all_ctrl.as_str())
    );
    let mut direct = String::new();
    rune_json::write_escaped_str(&mut direct, "a\"b\\c");
    assert_eq!(direct, r#""a\"b\\c""#);

    // Value::from helpers and JsonError Display/Error.
    assert_eq!(Value::from(true), Value::Bool(true));
    assert_eq!(Value::from(-5i32), Value::Int(-5));
    assert_eq!(Value::from(5u32), Value::Int(5));
    assert_eq!(Value::from(u64::MAX), Value::Uint(u64::MAX));
    assert_eq!(Value::from(42u64), Value::Int(42));
    let err = parse("nope").unwrap_err();
    assert!(err.to_string().contains("line 1, column 1"));
    let _dyn_err: &dyn core::error::Error = &err;

    // Non-finite floats rejected without leaving dangling keys.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            to_string(&Value::Float(bad)).unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
        let mut out = String::new();
        let mut w = JsonWriter::compact(&mut out);
        w.begin_object().unwrap();
        assert_eq!(
            w.field_f64("bad", bad).unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
        w.end_object().unwrap();
        w.finish().unwrap();
        assert_eq!(out, "{}");
    }

    // Invalid writer states.
    let mut out = String::new();
    let mut w = JsonWriter::compact(&mut out);
    assert_eq!(
        w.key("x").unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );
    w.null().unwrap();
    assert_eq!(
        w.null().unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );
    w.finish().unwrap();

    let mut out = String::new();
    let mut w = JsonWriter::compact(&mut out);
    w.begin_array().unwrap();
    assert_eq!(
        w.field_f64("x", f64::NAN).unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );
    assert_eq!(
        w.end_object().unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );
    assert_eq!(
        w.finish().unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );

    let mut out = String::new();
    assert_eq!(
        JsonWriter::compact(&mut out).finish().unwrap_err().kind,
        JsonErrorKind::InvalidWriterState
    );

    // Writer container stack spills cleanly past inline 128-bit depth.
    let mut deep_out = String::new();
    let mut w = JsonWriter::compact(&mut deep_out);
    for i in 0..200 {
        if i % 2 == 0 {
            w.begin_array().unwrap();
        } else {
            w.begin_object().unwrap();
            w.key("x").unwrap();
        }
    }
    w.i64(1).unwrap();
    for i in (0..200).rev() {
        if i % 2 == 0 {
            w.end_array().unwrap();
        } else {
            w.end_object().unwrap();
        }
    }
    w.finish().unwrap();
    let deep_opts = ParseOptions::new().max_depth(200);
    let deep_val = parse_owned_with(&deep_out, deep_opts).unwrap();
    assert_eq!(to_string(&deep_val).unwrap(), deep_out);
}

#[test]
fn workspace_fixtures_and_lottie_roundtrip() {
    for (name, src) in [
        ("expressive_press.json", FIXTURE_EXPRESSIVE_PRESS),
        ("menu.json", FIXTURE_MENU),
        ("buttons.json", FIXTURE_A11Y_BUTTONS),
    ] {
        let doc = parse_with(src, ParseOptions::new().reject_duplicate_keys(true))
            .unwrap_or_else(|e| panic!("{name} failed: {e}"));
        let v1 = doc.root().to_value();
        let compact = to_string(&v1).unwrap();
        let v2 = parse_owned_with(&compact, ParseOptions::new().reject_duplicate_keys(true))
            .unwrap_or_else(|e| panic!("{name} round-trip failed: {e}"));
        assert_eq!(v1, v2, "{name} mismatch");
    }

    let lottie = r#"{
        "v": "5.12.2",
        "fr": 60,
        "ip": 0,
        "op": 120,
        "w": 512,
        "h": 512,
        "nm": "spinner\u2014accent",
        "ddd": 0,
        "assets": [],
        "layers": [
            {
                "ty": 4,
                "nm": "ring",
                "ks": {
                    "o": {"a": 0, "k": 100},
                    "r": {"a": 1, "k": [{"t": 0, "s": [0]}, {"t": 120, "s": [360]}]}
                },
                "shapes": [{"ty": "el", "p": {"k": [0, 0]}, "s": {"k": [120, 120]}}]
            }
        ]
    }"#;
    let doc = parse_with(lottie, ParseOptions::new().reject_duplicate_keys(true)).unwrap();
    let root = doc.root();
    assert_eq!(root.get("v").and_then(Node::as_str), Some("5.12.2"));
    assert!(root.get("v").unwrap().is_borrowed_str());
    assert_eq!(
        root.get("nm").and_then(Node::as_str),
        Some("spinner—accent")
    );
    assert!(!root.get("nm").unwrap().is_borrowed_str());
    let ring = root.get("layers").unwrap().index(0).unwrap();
    assert_eq!(ring.get("nm").and_then(Node::as_str), Some("ring"));
    assert!(ring.get("nm").unwrap().is_borrowed_str());
    let end_angle = ring
        .get("ks")
        .unwrap()
        .get("r")
        .unwrap()
        .get("k")
        .unwrap()
        .index(1)
        .unwrap()
        .get("s")
        .unwrap()
        .index(0)
        .unwrap()
        .as_i64();
    assert_eq!(end_angle, Some(360));
}

#[test]
fn value_iterative_traits_on_deep_tree_and_small_stack() {
    // Verify Debug and PartialEq semantics on scalars and small nested values.
    let sample = Value::Object(vec![
        (
            "a".into(),
            Value::Array(vec![Value::Int(1), Value::Object(vec![])]),
        ),
        ("b".into(), Value::Null),
    ]);
    assert_eq!(
        format!("{sample:?}"),
        r#"Object([("a", Array([Int(1), Object([])])), ("b", Null)])"#
    );
    assert_eq!(
        format!("{:#?}", Value::Array(vec![Value::Int(1), Value::Int(2)])),
        "Array([\n    Int(1),\n    Int(2),\n])"
    );
    assert_eq!(
        format!(
            "{:#?}",
            Value::Object(vec![
                ("k".into(), Value::Bool(true)),
                ("n".into(), Value::Int(2)),
            ])
        ),
        "Object([\n    (\"k\", Bool(true)),\n    (\"n\", Int(2)),\n])"
    );
    assert_eq!(Value::Float(-0.0), Value::Float(0.0));
    assert_ne!(Value::Float(f64::NAN), Value::Float(f64::NAN));
    assert_eq!(Value::Int(1), Value::Uint(1));
    assert_eq!(Value::Uint(1), Value::Int(1));
    assert_ne!(Value::Int(-1), Value::Uint(u64::MAX));
    assert_eq!(Value::Int(i64::MAX), Value::Uint(i64::MAX as u64));
    assert_ne!(
        Value::Object(vec![
            ("a".into(), Value::Int(1)),
            ("b".into(), Value::Int(2))
        ]),
        Value::Object(vec![
            ("b".into(), Value::Int(2)),
            ("a".into(), Value::Int(1))
        ])
    );

    // 20,000-deep owned Value on a 512 KiB stack thread: build, clone, eq, debug, drop.
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            const DEPTH: usize = 20_000;
            let mut deep = Value::Int(42);
            let mut diff = Value::Int(99);
            for i in 0..DEPTH {
                if i % 2 == 0 {
                    deep = Value::Array(vec![deep]);
                    diff = Value::Array(vec![diff]);
                } else {
                    deep = Value::Object(vec![("k".into(), deep)]);
                    diff = Value::Object(vec![("k".into(), diff)]);
                }
            }
            let cloned = deep.clone();
            assert_eq!(deep, cloned);
            assert_ne!(deep, diff);
            let formatted = format!("{deep:?}");
            assert!(formatted.contains("Int(42)"));
            assert!(formatted.len() > DEPTH * 10);
            drop(formatted);
            drop(cloned);
            drop(diff);
            drop(deep);

            let deep_json = format!("{}{}", "[".repeat(DEPTH), "]".repeat(DEPTH));
            let parsed =
                parse_owned_with(&deep_json, ParseOptions::new().max_depth(DEPTH)).unwrap();
            let parsed_clone = parsed.clone();
            assert_eq!(parsed, parsed_clone);
            drop(parsed_clone);
            drop(parsed);
        })
        .expect("spawn 512 KiB stack thread");
    handle
        .join()
        .expect("512 KiB stack thread succeeded without overflow");
}

#[test]
fn writer_rejects_non_rfc_whitespace_indent() {
    for good in ["", " ", "  ", "\t", "\r\n\t "] {
        let mut out = String::new();
        let mut w = JsonWriter::with_indent(&mut out, good);
        w.begin_array().unwrap();
        w.i64(1).unwrap();
        w.end_array().unwrap();
        w.finish().unwrap();
        assert_eq!(
            parse_owned(&out).unwrap(),
            Value::Array(vec![Value::Int(1)])
        );
    }

    for bad in [
        "1", "  x", "a", "//", "\x0b", "\x0c", "\u{00a0}", "\u{feff}",
    ] {
        let res = std::panic::catch_unwind(|| {
            let mut out = String::new();
            drop(JsonWriter::with_indent(&mut out, bad));
        });
        assert!(res.is_err(), "expected panic for invalid indent {bad:?}");
    }
}
