//! Strict TOML v1.0.0 conformance, writer, iterative-depth, and `DocumentMut` edit tests.

use rune_toml::{
    DEFAULT_MAX_DEPTH, Date, Datetime, DocumentMut, Offset, ParseOptions, Time, TomlErrorKind,
    Value, format_value, parse, parse_with, to_string, try_to_string,
};

fn assert_err_kind(input: &str, expected: TomlErrorKind) {
    match parse(input) {
        Ok(val) => panic!("expected error {expected:?} for {input:?}, got {val:?}"),
        Err(err) => assert_eq!(err.kind, expected, "unexpected error for {input:?}: {err}"),
    }
}

#[test]
fn empty_and_comments() {
    assert_eq!(parse("").unwrap(), Value::Table(Vec::new()));
    assert_eq!(
        parse("   \t\n# full-line comment\r\n\t# tab-indented\r\n").unwrap(),
        Value::Table(Vec::new())
    );
    let doc = parse("a = 1 # trailing\nb = 2\t# trailing tab").unwrap();
    assert_eq!(doc.get("a").and_then(Value::as_integer), Some(1));
    assert_eq!(doc.get("b").and_then(Value::as_integer), Some(2));

    assert_err_kind("a = 1 # bad \x00 ctrl\n", TomlErrorKind::InvalidControlChar);
    assert_err_kind("a = 1 # bad \x7f del\n", TomlErrorKind::InvalidControlChar);
    assert_err_kind("a = 1 # bare cr\rb = 2", TomlErrorKind::BareCarriageReturn);
    assert_err_kind("a = 1\rb = 2", TomlErrorKind::BareCarriageReturn);
    assert_err_kind("a = 1 b = 2", TomlErrorKind::ExpectedNewline);
}

#[test]
fn keys_bare_quoted_and_dotted() {
    let dup = r#"
bare = 1
"" = "empty-basic"
'' = "dup"
"#;
    assert_err_kind(dup, TomlErrorKind::DuplicateKey);

    let ok = parse(
        r#"
bare-key = 1
bare_key = 2
1234 = 3
"" = "empty"
"127.0.0.1" = "loopback"
'quoted "key"' = true
site."google.com" = 1
a . "b" . 'c' = 42
1.2 = "dotted-digits"
"#,
    )
    .unwrap();
    assert_eq!(ok.get("bare-key").and_then(Value::as_integer), Some(1));
    assert_eq!(ok.get("bare_key").and_then(Value::as_integer), Some(2));
    assert_eq!(ok.get("1234").and_then(Value::as_integer), Some(3));
    assert_eq!(ok.get("").and_then(Value::as_str), Some("empty"));
    assert_eq!(
        ok.get("127.0.0.1").and_then(Value::as_str),
        Some("loopback")
    );
    assert_eq!(ok.get("quoted \"key\"").and_then(Value::as_bool), Some(true));
    assert_eq!(
        ok.get_path(&["site", "google.com"])
            .and_then(Value::as_integer),
        Some(1)
    );
    assert_eq!(
        ok.get_path(&["a", "b", "c"]).and_then(Value::as_integer),
        Some(42)
    );
    assert_eq!(
        ok.get_path(&["1", "2"]).and_then(Value::as_str),
        Some("dotted-digits")
    );

    assert_err_kind("\"\"\"multi\"\"\" = 1", TomlErrorKind::MultilineKey);
    assert_err_kind("'''multi''' = 1", TomlErrorKind::MultilineKey);
    assert_err_kind("= 1", TomlErrorKind::ExpectedKey);
    assert_err_kind(".a = 1", TomlErrorKind::ExpectedKey);
    assert_err_kind("a. = 1", TomlErrorKind::ExpectedKey);
    assert_err_kind("a..b = 1", TomlErrorKind::ExpectedKey);
    assert_err_kind("a = ", TomlErrorKind::ExpectedValue);
    assert_err_kind("a = # nope", TomlErrorKind::ExpectedValue);
}

#[test]
fn strings_basic_literal_and_multiline() {
    let doc = parse(
        "esc = \"\\b\\t\\n\\f\\r\\\"\\\\\\u0041\\U0001F600\"\n\
         lit = 'C:\\tmp\\demo\\file.txt'\n\
         tab = \"a\tb\"\n\
         mlb_trim = \"\"\"\nline1\nline2\"\"\"\n\
         mlb_crlf = \"\"\"\r\nhi\"\"\"\n\
         mlb_keep_space = \"\"\" \nline\"\"\"\n\
         mlb_cont = \"\"\"\nThe quick \\\n  \t  brown \\\r\n\n  fox\"\"\"\n\
         mlb_q0 = \"\"\"\"\"\"\n\
         mlb_q1 = \"\"\"a\"\"\"\"\n\
         mlb_q2 = \"\"\"a\"\"\"\"\"\n\
         mlb_q3 = \"\"\"a\\\"\"\"\"\"\"\n\
         mll = '''\nno \\n escape'''\n\
         mll_q2 = '''x'''''\n",
    )
    .unwrap();
    assert_eq!(
        doc.get("esc").and_then(Value::as_str),
        Some("\u{0008}\t\n\u{000C}\r\"\\A\u{1F600}")
    );
    assert_eq!(
        doc.get("lit").and_then(Value::as_str),
        Some(r"C:\tmp\demo\file.txt")
    );
    assert_eq!(doc.get("tab").and_then(Value::as_str), Some("a\tb"));
    assert_eq!(
        doc.get("mlb_trim").and_then(Value::as_str),
        Some("line1\nline2")
    );
    assert_eq!(doc.get("mlb_crlf").and_then(Value::as_str), Some("hi"));
    assert_eq!(
        doc.get("mlb_keep_space").and_then(Value::as_str),
        Some(" \nline")
    );
    assert_eq!(
        doc.get("mlb_cont").and_then(Value::as_str),
        Some("The quick brown fox")
    );
    assert_eq!(doc.get("mlb_q0").and_then(Value::as_str), Some(""));
    assert_eq!(doc.get("mlb_q1").and_then(Value::as_str), Some("a\""));
    assert_eq!(doc.get("mlb_q2").and_then(Value::as_str), Some("a\"\""));
    assert_eq!(doc.get("mlb_q3").and_then(Value::as_str), Some("a\"\"\""));
    assert_eq!(
        doc.get("mll").and_then(Value::as_str),
        Some("no \\n escape")
    );
    assert_eq!(doc.get("mll_q2").and_then(Value::as_str), Some("x''"));

    // Invalid strings and escapes.
    assert_err_kind("s = \"unterminated", TomlErrorKind::UnterminatedString);
    assert_err_kind("s = \"line\nbreak\"", TomlErrorKind::UnterminatedString);
    assert_err_kind("s = 'line\nbreak'", TomlErrorKind::UnterminatedString);
    assert_err_kind("s = \"\\a\"", TomlErrorKind::InvalidEscape);
    assert_eq!(parse_with("s = \"\\e\"", ParseOptions::strict_v1_0()).unwrap_err().kind, TomlErrorKind::InvalidEscape);
    assert_eq!(parse_with("s = \"\\x41\"", ParseOptions::strict_v1_0()).unwrap_err().kind, TomlErrorKind::InvalidEscape);
    assert_err_kind("s = \"\\u004\"", TomlErrorKind::InvalidUnicodeEscape);
    assert_err_kind("s = \"\\uD800\"", TomlErrorKind::InvalidUnicodeEscape);
    assert_err_kind("s = \"\\U00110000\"", TomlErrorKind::InvalidUnicodeEscape);
    assert_err_kind("s = \"bad\x01ctrl\"", TomlErrorKind::InvalidControlChar);
    assert_err_kind("s = 'bad\x7fctrl'", TomlErrorKind::InvalidControlChar);
    assert_err_kind("s = \"\"\"a\"\"\"\"\"\"", TomlErrorKind::InvalidMultilineQuote);
    assert_err_kind("s = '''a''''''", TomlErrorKind::InvalidMultilineQuote);
    assert_err_kind(
        "s = \"\"\"bad \\ # comment\n\"\"\"",
        TomlErrorKind::InvalidEscape,
    );
    assert_err_kind("s = \"\"\"bare\rcr\"\"\"", TomlErrorKind::BareCarriageReturn);
}

#[test]
fn integers_floats_and_booleans() {
    let doc = parse(
        "zero = 0\n\
         pzero = +0\n\
         nzero = -0\n\
         pos = +99\n\
         neg = -17\n\
         us = 1_000_000\n\
         max = 9_223_372_036_854_775_807\n\
         min = -9_223_372_036_854_775_808\n\
         hex = 0x00_de_AD_be_ef\n\
         oct = 0o0_755\n\
         bin = 0b1101_0110\n\
         f1 = 3.25\n\
         f2 = -0.0\n\
         f3 = +0.0\n\
         f4 = 5e+22\n\
         f5 = 1e06\n\
         f6 = 6.626e-34\n\
         f7 = 224_617.445_991_228\n\
         f8 = 0e0\n\
         pinf = +inf\n\
         inf = inf\n\
         ninf = -inf\n\
         nan = nan\n\
         pnan = +nan\n\
         nnan = -nan\n\
         t = true\n\
         f = false\n",
    )
    .unwrap();
    assert_eq!(doc.get("zero").and_then(Value::as_integer), Some(0));
    assert_eq!(doc.get("pzero").and_then(Value::as_integer), Some(0));
    assert_eq!(doc.get("nzero").and_then(Value::as_integer), Some(0));
    assert_eq!(doc.get("pos").and_then(Value::as_integer), Some(99));
    assert_eq!(doc.get("neg").and_then(Value::as_integer), Some(-17));
    assert_eq!(doc.get("us").and_then(Value::as_integer), Some(1_000_000));
    assert_eq!(doc.get("max").and_then(Value::as_integer), Some(i64::MAX));
    assert_eq!(doc.get("min").and_then(Value::as_integer), Some(i64::MIN));
    assert_eq!(doc.get("hex").and_then(Value::as_integer), Some(0xDEAD_BEEF));
    assert_eq!(doc.get("oct").and_then(Value::as_integer), Some(0o755));
    assert_eq!(doc.get("bin").and_then(Value::as_integer), Some(0b1101_0110));

    let f1 = doc.get("f1").and_then(Value::as_float).unwrap();
    assert_eq!(f1.to_bits(), 3.25_f64.to_bits());
    let f2 = doc.get("f2").and_then(Value::as_float).unwrap();
    assert_eq!(f2.to_bits(), (-0.0_f64).to_bits());
    let f3 = doc.get("f3").and_then(Value::as_float).unwrap();
    assert_eq!(f3.to_bits(), 0.0_f64.to_bits());
    assert!(doc.get("f4").and_then(Value::as_float).unwrap() > 4e22);
    assert_eq!(
        doc.get("f5").and_then(Value::as_float).unwrap().to_bits(),
        1_000_000.0_f64.to_bits()
    );
    assert!(doc.get("f6").and_then(Value::as_float).unwrap() > 0.0);
    assert!(doc.get("f7").and_then(Value::as_float).unwrap() > 224_617.0);
    assert_eq!(
        doc.get("f8").and_then(Value::as_float).unwrap().to_bits(),
        0.0_f64.to_bits()
    );
    assert_eq!(
        doc.get("pinf").and_then(Value::as_float),
        Some(f64::INFINITY)
    );
    assert_eq!(
        doc.get("inf").and_then(Value::as_float),
        Some(f64::INFINITY)
    );
    assert_eq!(
        doc.get("ninf").and_then(Value::as_float),
        Some(f64::NEG_INFINITY)
    );
    assert!(doc.get("nan").and_then(Value::as_float).unwrap().is_nan());
    assert!(doc.get("pnan").and_then(Value::as_float).unwrap().is_nan());
    let nnan = doc.get("nnan").and_then(Value::as_float).unwrap();
    assert!(nnan.is_nan() && nnan.is_sign_negative());
    assert!(doc.get("t").and_then(Value::as_bool).unwrap());
    assert!(!doc.get("f").and_then(Value::as_bool).unwrap());

    for bad in [
        "x = 00",
        "x = 01",
        "x = +01",
        "x = -00",
        "x = 0_0",
        "x = _1",
        "x = 1_",
        "x = 1__2",
        "x = +0x1",
        "x = -0b1",
        "x = 0X1",
        "x = 0x_1",
        "x = 0x1_",
        "x = 0o8",
        "x = 0b2",
        "x = .5",
        "x = 1.",
        "x = 1.e5",
        "x = 1e",
        "x = 1e+",
        "x = 01.5",
        "x = 1_.5",
        "x = 1._5",
        "x = 1.5_",
        "x = 1e_5",
        "x = 1.2.3",
    ] {
        assert_err_kind(bad, TomlErrorKind::InvalidNumber);
    }
    assert_err_kind("x = 9223372036854775808", TomlErrorKind::NumberOutOfRange);
    assert_err_kind("x = -9223372036854775809", TomlErrorKind::NumberOutOfRange);
    assert_err_kind("x = 0x8000_0000_0000_0000", TomlErrorKind::NumberOutOfRange);
    assert_err_kind("x = True", TomlErrorKind::InvalidLiteral);
    assert_err_kind("x = NaN", TomlErrorKind::InvalidLiteral);
    assert_err_kind("x = Inf", TomlErrorKind::InvalidLiteral);
}

#[test]
fn datetimes_rfc3339() {
    let doc = parse(
        "odt1 = 1979-05-27T07:32:00Z\n\
         odt2 = 1979-05-27t00:32:00.999999-07:00\n\
         odt3 = 1979-05-27 07:32:00.1234567899+05:30\n\
         odt_unk = 1990-12-31T23:59:60-00:00\n\
         odt_p0 = 1990-12-31T23:59:60+00:00\n\
         ldt = 2024-02-29T23:59:59\n\
         ld = 2000-02-29\n\
         lt = 07:32:00.5\n\
         leap = 23:59:60\n",
    )
    .unwrap();
    let odt1 = doc.get("odt1").and_then(Value::as_datetime).unwrap();
    assert!(odt1.is_offset_datetime());
    assert_eq!(
        odt1,
        Datetime {
            date: Some(Date {
                year: 1979,
                month: 5,
                day: 27,
            }),
            time: Some(Time {
                hour: 7,
                minute: 32,
                second: 0,
                nanosecond: 0,
            }),
            offset: Some(Offset::Z),
        }
    );
    assert_eq!(odt1.to_string(), "1979-05-27T07:32:00Z");

    let odt2 = doc.get("odt2").and_then(Value::as_datetime).unwrap();
    assert_eq!(odt2.to_string(), "1979-05-27T00:32:00.999999-07:00");
    assert_eq!(odt2.offset, Some(Offset::Custom { minutes: -420 }));

    let odt3 = doc.get("odt3").and_then(Value::as_datetime).unwrap();
    assert_eq!(odt3.time.unwrap().nanosecond, 123_456_789);
    assert_eq!(odt3.offset, Some(Offset::Custom { minutes: 330 }));

    let odt_unk = doc.get("odt_unk").and_then(Value::as_datetime).unwrap();
    assert_eq!(odt_unk.offset, Some(Offset::UnknownUtc));
    assert_eq!(odt_unk.time.unwrap().second, 60);
    assert_eq!(odt_unk.to_string(), "1990-12-31T23:59:60-00:00");

    let odt_p0 = doc.get("odt_p0").and_then(Value::as_datetime).unwrap();
    assert_eq!(odt_p0.offset, Some(Offset::Custom { minutes: 0 }));
    assert_eq!(odt_p0.to_string(), "1990-12-31T23:59:60+00:00");
    assert_ne!(odt_unk.offset, odt_p0.offset);
    assert_ne!(odt_unk.offset, Some(Offset::Z));

    let leap = doc.get("leap").and_then(Value::as_datetime).unwrap();
    assert_eq!(leap.time.unwrap().second, 60);

    assert!(doc.get("ldt").and_then(Value::as_datetime).unwrap().is_local_datetime());
    assert!(doc.get("ld").and_then(Value::as_datetime).unwrap().is_local_date());
    let lt = doc.get("lt").and_then(Value::as_datetime).unwrap();
    assert!(lt.is_local_time());
    assert_eq!(lt.to_string(), "07:32:00.5");
    assert_eq!("1979-05-27".parse::<Datetime>().unwrap().date.unwrap().day, 27);

    for bad in [
        "d = 2023-02-29",
        "d = 1900-02-29",
        "d = 2024-13-01",
        "d = 2024-04-31",
        "d = 2024-01-01Z",
        "d = 07:32:00Z",
        "d = 24:00:00",
        "d = 23:59:61",
        "d = 2024-01-01T00:00:00.",
        "d = 2024-01-01T00:00:00+24:00",
        "d = 2024-01-01T00:00:00+00:60",
    ] {
        assert_err_kind(bad, TomlErrorKind::InvalidDatetime);
    }
    assert_eq!(parse_with("d = 07:32", ParseOptions::strict_v1_0()).unwrap_err().kind, TomlErrorKind::InvalidDatetime);
    assert_err_kind("d = 2024-01-01\t00:00:00", TomlErrorKind::ExpectedNewline);
}

#[test]
fn arrays_inline_tables_and_redefinition_rules() {
    let doc = parse(
        "arr = [\n  1, # inline\n  \"two\",\n  { a = 3, b.c = 4 },\n  [\n    true,\n  ],\n]\n\
         empty_tbl = {}\n\
         [a.b]\n\
         x = 1\n\
         [a]\n\
         y = 2\n\
         [[items]]\n\
         name = \"first\"\n\
         [items.meta]\n\
         id = 1\n\
         [[items]]\n\
         name = \"second\"\n\
         [fruit]\n\
         apple.color = \"red\"\n\
         apple.taste.sweet = true\n\
         [fruit.apple.texture]\n\
         smooth = true\n",
    )
    .unwrap();
    assert_eq!(doc.get("arr").and_then(Value::as_array).unwrap().len(), 4);
    assert_eq!(
        doc.get_path(&["a", "b", "x"]).and_then(Value::as_integer),
        Some(1)
    );
    assert_eq!(
        doc.get_path(&["a", "y"]).and_then(Value::as_integer),
        Some(2)
    );
    let items = doc.get("items").and_then(Value::as_array).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0]
            .get_path(&["meta", "id"])
            .and_then(Value::as_integer),
        Some(1)
    );
    assert_eq!(items[1].get("name").and_then(Value::as_str), Some("second"));
    assert_eq!(
        doc.get_path(&["fruit", "apple", "texture", "smooth"])
            .and_then(Value::as_bool),
        Some(true)
    );

    assert_eq!(
        parse("t = { a = 1, }").unwrap().get_path(&["t", "a"]),
        Some(&Value::Integer(1))
    );
    assert_eq!(
        parse("t = {\n a = 1 }").unwrap().get_path(&["t", "a"]),
        Some(&Value::Integer(1))
    );
    assert_eq!(
        parse("t = { a = 1 # c\n}").unwrap().get_path(&["t", "a"]),
        Some(&Value::Integer(1))
    );
    assert_err_kind("t = { , }", TomlErrorKind::ExpectedKey);
    assert_err_kind("t = { a = 1, , b = 2 }", TomlErrorKind::ExpectedKey);
    assert_err_kind("t = { a = 1\n b = 2 }", TomlErrorKind::ExpectedCommaOrEnd);
    assert_err_kind("t = { a =\n 1 }", TomlErrorKind::NewlineInInlineTable);
    assert_err_kind("t = { a = # c\n 1 }", TomlErrorKind::NewlineInInlineTable);
    assert_err_kind("t = { a = 1 }\nt.b = 2", TomlErrorKind::ImmutableInlineTable);
    assert_err_kind(
        "t = { a = 1 }\n[t.sub]\nx = 2",
        TomlErrorKind::ImmutableInlineTable,
    );
    assert_err_kind(
        "t = { a = { b = 1 }, a.c = 2 }",
        TomlErrorKind::ImmutableInlineTable,
    );
    assert_err_kind("t = { a = 1, a = 2 }", TomlErrorKind::DuplicateKey);

    assert_err_kind("a = [,]", TomlErrorKind::ExpectedValue);
    assert_err_kind("a = [1, , 2]", TomlErrorKind::ExpectedValue);
    assert_err_kind("a = [1 2]", TomlErrorKind::ExpectedCommaOrEnd);
    assert_err_kind("a = [1", TomlErrorKind::UnexpectedEof);

    assert_err_kind("a = 1\na = 2", TomlErrorKind::DuplicateKey);
    assert_err_kind("[a]\n[a]", TomlErrorKind::DuplicateTable);
    assert_err_kind("a.b = 1\n[a]\nc = 2", TomlErrorKind::DuplicateTable);
    assert_err_kind("[a.b]\nx = 1\n[a]\nb.y = 2", TomlErrorKind::DuplicateKey);
    assert_err_kind("a = []\n[[a]]", TomlErrorKind::RedefinedTable);
    assert_err_kind("[[a]]\n[a]", TomlErrorKind::RedefinedTable);
    assert_err_kind("[a]\n[[a]]", TomlErrorKind::RedefinedTable);
    assert_err_kind("[a]\nb = 1\n[a.b]", TomlErrorKind::RedefinedTable);
    assert_err_kind("[]", TomlErrorKind::ExpectedKey);
    assert_err_kind("[[a]", TomlErrorKind::ExpectedTableClose);
    assert_err_kind("[a] b = 1", TomlErrorKind::ExpectedNewline);
}

#[test]
fn depth_limit_and_error_location() {
    assert_eq!(DEFAULT_MAX_DEPTH, 128);
    let ok_src = format!("a = {}{}", "[".repeat(128), "]".repeat(128));
    assert!(parse(&ok_src).is_ok());

    let deep_src = format!("a = {}{}", "[".repeat(129), "]".repeat(129));
    assert_err_kind(&deep_src, TomlErrorKind::MaxDepthExceeded);

    let deeper = format!("a = {}{}", "[".repeat(2000), "]".repeat(2000));
    let val = parse_with(&deeper, ParseOptions::new().max_depth(2048)).unwrap();
    let cloned = val.clone();
    assert_eq!(val, cloned);
    drop(cloned);
    drop(val);

    let err = parse("a = 1\nb = 2\nc = 01\n").unwrap_err();
    assert_eq!(err.kind, TomlErrorKind::InvalidNumber);
    assert_eq!(err.line, 3);
    assert_eq!(err.col, 5);
    assert_eq!(err.offset, 16);
}

#[test]
fn writer_round_trip() {
    let src = "\
title = \"demo\"
whole = 4.0
nzero = -0.0
inf = inf
empty_arr = []
empty_tbl = {}

[package]
name = \"my-app\"
\"spaced key\" = true

[package.meta]
count = 7

[[bin]]
name = \"first\"

[[bin]]
name = \"second\"
";
    let parsed = parse(src).unwrap();
    let written = to_string(&parsed).unwrap();
    assert!(written.contains("whole = 4.0"));
    assert!(written.contains("nzero = -0.0"));
    assert_eq!(parse(&written).unwrap(), parsed);
    assert_eq!(
        format_value(&Value::Table(vec![
            ("git".into(), Value::from("https://example.com")),
            ("rev".into(), Value::from("abc123")),
        ])),
        "{ git = \"https://example.com\", rev = \"abc123\" }"
    );
    assert_eq!(
        to_string(&Value::Integer(1)).unwrap_err().kind,
        TomlErrorKind::InvalidRootValue
    );
}

#[test]
fn document_mut_surgical_edits() {
    let original = "\
# Top file comment
[package]
name = \"demo\" # keep inline comment
version = \"0.1.0\"

# Dependencies section
[dependencies]
serde = \"1\"
rune = { git = \"https://github.com/anomalyco/rune\", branch = \"dev\", tag = \"v0\" }

[workspace]
members = [
    \"crates/a\",
    \"crates/b\",
] # workspace members
";
    let mut doc: DocumentMut = original.parse().unwrap();
    assert_eq!(doc.to_string(), original);

    // No-op update leaves source byte-for-byte identical.
    assert!(
        !doc.set(
            &["dependencies", "rune", "git"],
            Value::from("https://github.com/anomalyco/rune"),
        )
        .unwrap()
    );
    assert_eq!(doc.as_str(), original);

    // Consecutive edits on the same inline table (matching rune-cli pin sync).
    assert!(
        doc.set(&["dependencies", "rune", "rev"], Value::from("deadbeef"))
            .unwrap()
    );
    assert_eq!(
        doc.remove(&["dependencies", "rune", "branch"]).unwrap(),
        Some(Value::from("dev"))
    );
    assert_eq!(
        doc.remove(&["dependencies", "rune", "tag"]).unwrap(),
        Some(Value::from("v0"))
    );

    // Replace workspace.members preserving inline comment and surrounding formatting.
    assert!(
        doc.set(
            &["workspace", "members"],
            Value::Array(vec![Value::from("crates/a")]),
        )
        .unwrap()
    );

    // Upsert [patch.crates-io] inline entry without emitting an empty [patch] header.
    let patch_val = Value::Table(vec![
        ("git".into(), Value::from("https://github.com/anomalyco/rune")),
        ("rev".into(), Value::from("deadbeef")),
    ]);
    assert!(
        doc.set_inline(&["patch", "crates-io", "taffy"], patch_val)
            .unwrap()
    );

    // Insert new scalar inside [dependencies] before the blank line + [workspace].
    assert!(doc.set(&["dependencies", "log"], Value::from("0.4")).unwrap());

    // Remove a scalar line while preserving adjacent comments.
    assert_eq!(
        doc.remove(&["package", "version"]).unwrap(),
        Some(Value::from("0.1.0"))
    );

    let out = doc.as_str();
    assert!(out.contains("# Top file comment\n"));
    assert!(out.contains("name = \"demo\" # keep inline comment\n"));
    assert!(!out.contains("version ="));
    assert!(out.contains("# Dependencies section\n"));
    assert!(out.contains(
        "rune = { git = \"https://github.com/anomalyco/rune\", rev = \"deadbeef\" }\nlog = \"0.4\"\n\n[workspace]\n"
    ));
    assert!(out.contains("members = [\"crates/a\"] # workspace members\n"));
    assert!(!out.contains("[patch]\n"));
    assert!(out.contains(
        "\n\n[patch.crates-io]\ntaffy = { git = \"https://github.com/anomalyco/rune\", rev = \"deadbeef\" }\n"
    ));

    // Re-parse verifies strict validity and exact values.
    let reparsed = parse(out).unwrap();
    assert_eq!(
        reparsed
            .get_path(&["dependencies", "rune", "rev"])
            .and_then(Value::as_str),
        Some("deadbeef")
    );
    assert!(reparsed.get_path(&["dependencies", "rune", "branch"]).is_none());

    // Remove whole [patch.crates-io] section cleanly (including inline table taffy, not leaving taffy = {}).
    assert!(doc.remove(&["patch", "crates-io"]).unwrap().is_some());
    assert!(!doc.as_str().contains("[patch.crates-io]"));
    assert!(!doc.as_str().contains("taffy"));
    assert!(!doc.contains(&["patch", "crates-io"]));

    // Error cases leave document unchanged.
    assert_eq!(doc.remove(&[]).unwrap_err().kind, TomlErrorKind::InvalidPath);
    assert_eq!(
        doc.set(&["package", "name", "child"], Value::from(1))
            .unwrap_err()
            .kind,
        TomlErrorKind::NotATable
    );
}

#[test]
fn document_mut_dotted_super_inline_and_crlf() {
    let mut dotted: DocumentMut = "dot.a = 1\n[other]\nx = 2\n".parse().unwrap();
    assert!(dotted.set(&["dot", "b"], Value::from(2)).unwrap());
    assert_eq!(dotted.as_str(), "dot.a = 1\ndot.b = 2\n[other]\nx = 2\n");

    let mut sup: DocumentMut = "[sup.sub]\nx = 1\n".parse().unwrap();
    assert!(sup.set(&["sup", "y"], Value::from(2)).unwrap());
    assert_eq!(sup.as_str(), "[sup.sub]\nx = 1\n\n[sup]\ny = 2\n");

    let mut sole: DocumentMut = "t = { only = 1 }\n".parse().unwrap();
    assert!(sole.remove(&["t", "only"]).unwrap().is_some());
    assert_eq!(sole.as_str(), "t = {}\n");
    assert!(sole.set(&["t", "k"], Value::from(2)).unwrap());
    assert_eq!(sole.as_str(), "t = { k = 2 }\n");

    let mut crlf: DocumentMut = "[pkg]\r\nname = \"a\"\r\n".parse().unwrap();
    assert!(crlf.set(&["pkg", "version"], Value::from("1.0")).unwrap());
    assert_eq!(crlf.as_str(), "[pkg]\r\nname = \"a\"\r\nversion = \"1.0\"\r\n");

    let mut ws: DocumentMut = "[workspace]\nmembers = [\"a\"]\n".parse().unwrap();
    let deps = Value::Table(vec![("serde".into(), Value::from("1"))]);
    assert!(ws.insert(&["dependencies"], deps).unwrap().is_none());
    assert_eq!(
        ws.as_str(),
        "[workspace]\nmembers = [\"a\"]\n\n[dependencies]\nserde = \"1\"\n"
    );
}

#[test]
fn writer_order_preservation_neg_nan_and_validation() {
    // Table preceding a scalar stays inline so insertion order round-trips identically.
    let ordered = Value::Table(vec![
        ("a".into(), Value::Table(Vec::new())),
        ("b".into(), Value::Integer(1)),
        (
            "c".into(),
            Value::Table(vec![("x".into(), Value::Integer(2))]),
        ),
    ]);
    let written = try_to_string(&ordered).unwrap();
    assert_eq!(written, "a = {}\nb = 1\n\n[c]\nx = 2\n");
    assert_eq!(parse(&written).unwrap(), ordered);

    let aot_before_scalar = Value::Table(vec![
        (
            "items".into(),
            Value::Array(vec![Value::Table(vec![("k".into(), Value::Integer(1))])]),
        ),
        ("after".into(), Value::Bool(true)),
    ]);
    let aot_written = try_to_string(&aot_before_scalar).unwrap();
    assert_eq!(aot_written, "items = [{ k = 1 }]\nafter = true\n");
    assert_eq!(parse(&aot_written).unwrap(), aot_before_scalar);

    // Negative NaN preserves sign on serialization and re-parse.
    let nan_doc = Value::Table(vec![
        ("pos".into(), Value::Float(f64::NAN)),
        ("neg".into(), Value::Float(-f64::NAN)),
    ]);
    let nan_str = to_string(&nan_doc).unwrap();
    assert_eq!(nan_str, "pos = nan\nneg = -nan\n");
    let reparsed_nan = parse(&nan_str).unwrap();
    assert!(!reparsed_nan.get("pos").and_then(Value::as_float).unwrap().is_sign_negative());
    assert!(reparsed_nan.get("neg").and_then(Value::as_float).unwrap().is_sign_negative());

    // Duplicate keys in constructed tables (small and >32) and invalid datetimes are rejected.
    let dup = Value::Table(vec![
        ("k".into(), Value::Integer(1)),
        ("k".into(), Value::Integer(2)),
    ]);
    assert_eq!(try_to_string(&dup).unwrap_err().kind, TomlErrorKind::DuplicateKey);

    let mut big = Vec::with_capacity(40);
    for i in 0..39 {
        big.push((format!("k{i}"), Value::Integer(i)));
    }
    big.push(("k0".into(), Value::Integer(99)));
    assert_eq!(
        try_to_string(&Value::Table(big)).unwrap_err().kind,
        TomlErrorKind::DuplicateKey
    );

    let empty_dt = Datetime {
        date: None,
        time: None,
        offset: None,
    };
    assert_eq!(
        try_to_string(&Value::Table(vec![("d".into(), Value::Datetime(empty_dt))]))
            .unwrap_err()
            .kind,
        TomlErrorKind::InvalidDatetime
    );

    let mut doc = DocumentMut::new();
    assert_eq!(
        doc.set(&["d"], Value::Datetime(empty_dt)).unwrap_err().kind,
        TomlErrorKind::InvalidDatetime
    );
    assert_eq!(
        doc.set(&["t"], dup).unwrap_err().kind,
        TomlErrorKind::DuplicateKey
    );
    assert!(doc.as_str().is_empty());
}

#[test]
fn document_mut_remove_section_with_inline_and_aot_descendants() {
    // Removing a section containing an inline table removes the whole section (not inner fields).
    let mut sec: DocumentMut = "[keep]\nk = 1\n\n[patch.crates-io]\ntaffy = { git = \"https://example.com\", rev = \"abc\" }\n"
        .parse()
        .unwrap();
    assert!(sec.remove(&["patch", "crates-io"]).unwrap().is_some());
    assert_eq!(sec.as_str(), "[keep]\nk = 1\n");

    // Removing a dotted group strictly inside an inline table only removes those leaves.
    let mut inner: DocumentMut = "foo = { a.b = { x = 1, y = 2 }, a.c = 3, d = 4 }\n"
        .parse()
        .unwrap();
    assert!(inner.remove(&["foo", "a"]).unwrap().is_some());
    assert_eq!(inner.as_str(), "foo = { d = 4 }\n");

    // Removing parent `a` also removes descendant `[[a.items]]` and `[a.items.meta]`.
    let mut aot: DocumentMut = "[a]\nx = 1\n[[a.items]]\ny = 2".parse().unwrap();
    assert!(aot.remove(&["a"]).unwrap().is_some());
    assert_eq!(aot.as_str(), "");

    let mut interleaved: DocumentMut = "[keep]
k = 0

[a]
x = 1

[[a.items]]
y = 2

[a.items.meta]
z = 3

[other]
m = 4

[[a.items]]
y = 5
"
    .parse()
    .unwrap();
    assert!(interleaved.remove(&["a"]).unwrap().is_some());
    assert_eq!(interleaved.as_str(), "[keep]\nk = 0\n\n[other]\nm = 4\n");
    assert!(!interleaved.contains(&["a"]));

    // Removing an array of tables directly removes every element section.
    let mut direct_aot: DocumentMut = "[[bin]]\nname = \"a\"\n\n[[bin]]\nname = \"b\"\n"
        .parse()
        .unwrap();
    assert!(direct_aot.remove(&["bin"]).unwrap().is_some());
    assert_eq!(direct_aot.as_str(), "");
}

#[test]
fn parse_real_workspace_cargo_toml() {
    let root_toml = include_str!("../../../Cargo.toml");
    let doc = parse(root_toml).unwrap();
    let members = doc
        .get_path(&["workspace", "members"])
        .and_then(Value::as_array)
        .unwrap();
    assert!(members.iter().any(|m| m.as_str() == Some("crates/rune-toml")));
    assert_eq!(
        doc.get_path(&["workspace", "dependencies", "rune-toml", "path"])
            .and_then(Value::as_str),
        Some("crates/rune-toml")
    );
    assert_eq!(
        doc.get_path(&["workspace", "package", "edition"])
            .and_then(Value::as_str),
        Some("2024")
    );
    assert_eq!(
        doc.get_path(&["profile", "dev", "package", "*", "debug"])
            .and_then(Value::as_bool),
        Some(false)
    );
}

#[test]
fn toml11_multiline_inline_tables_comments_and_trailing_commas() {
    let src = "\
[dependencies]
empty = {
    # intentionally empty
}
rune = {
    # upstream pin
    git = \"https://github.com/anomalyco/rune\",
    branch = \"dev\", # replaced during pin sync
    default-features = false,
    features = [\"std\"],
    meta = {
        tier = 1,
    },
}
";
    let parsed = parse(src).unwrap();
    assert_eq!(
        parsed
            .get_path(&["dependencies", "empty"])
            .and_then(Value::as_table)
            .map(<[(String, Value)]>::len),
        Some(0)
    );
    assert_eq!(
        parsed
            .get_path(&["dependencies", "rune", "git"])
            .and_then(Value::as_str),
        Some("https://github.com/anomalyco/rune")
    );
    assert_eq!(
        parsed
            .get_path(&["dependencies", "rune", "meta", "tier"])
            .and_then(Value::as_integer),
        Some(1)
    );

    let crlf = "[deps]\r\na = {\r\n    x = 1, # comment\r\n    y = 2,\r\n}\r\n";
    let crlf_doc = parse(crlf).unwrap();
    assert_eq!(crlf_doc.get_path(&["deps", "a", "y"]), Some(&Value::Integer(2)));

    let mut doc: DocumentMut = src.parse().unwrap();
    assert!(
        doc.set(&["dependencies", "rune", "rev"], Value::from("deadbeef"))
            .unwrap()
    );
    assert_eq!(
        doc.remove(&["dependencies", "rune", "branch"]).unwrap(),
        Some(Value::from("dev"))
    );
    let updated = doc.as_str();
    assert!(updated.contains("# upstream pin"));
    let reparsed = parse(updated).unwrap();
    assert_eq!(
        reparsed
            .get_path(&["dependencies", "rune", "rev"])
            .and_then(Value::as_str),
        Some("deadbeef")
    );
    assert!(reparsed.get_path(&["dependencies", "rune", "branch"]).is_none());
    assert_eq!(
        reparsed
            .get_path(&["dependencies", "rune", "meta", "tier"])
            .and_then(Value::as_integer),
        Some(1)
    );
}

#[test]
fn document_mut_multiline_inline_table_preserves_comments() {
    let mut trailing: DocumentMut = "\
t = {
    a = \"x # y\", # keep — first, ok
    b = 2, # drop second
}
"
    .parse()
    .unwrap();
    assert!(trailing.set(&["t", "c"], Value::from(3)).unwrap());
    assert_eq!(
        trailing.as_str(),
        "\
t = {
    a = \"x # y\", # keep — first, ok
    b = 2, # drop second
    c = 3,
}
"
    );
    assert_eq!(trailing.remove(&["t", "c"]).unwrap(), Some(Value::from(3)));
    assert_eq!(trailing.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(
        trailing.as_str(),
        "t = {\n    a = \"x # y\", # keep — first, ok\n}\n"
    );
    assert_eq!(parse(trailing.as_str()).unwrap().get_path(&["t", "a"]), Some(&Value::from("x # y")));

    let mut plain: DocumentMut = "t = {\n    a = 1 # keep, no comma\n}\n".parse().unwrap();
    assert!(plain.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(plain.as_str(), "t = {\n    a = 1, # keep, no comma\n    b = 2\n}\n");
    assert_eq!(plain.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(plain.as_str(), "t = {\n    a = 1, # keep, no comma\n}\n");

    let mut single: DocumentMut = "t = { a = 1, }\n".parse().unwrap();
    assert!(single.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(single.as_str(), "t = { a = 1, b = 2, }\n");
    assert_eq!(single.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(single.as_str(), "t = { a = 1, }\n");

    let mut same_brace: DocumentMut = "t = {\n    a = 1, # keep\n    b = 2 }\n".parse().unwrap();
    assert_eq!(same_brace.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(same_brace.as_str(), "t = {\n    a = 1, # keep\n}\n");

    let mut lead: DocumentMut = "t = {\n    a = 1 # x, y\n    , b = 2 # drop\n}\n".parse().unwrap();
    assert_eq!(lead.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(lead.as_str(), "t = {\n    a = 1 # x, y\n}\n");

    let mut own_comma: DocumentMut = "t = {\n    a = 1,\n    b = 2\n    # mid\n    ,\n}\n".parse().unwrap();
    assert_eq!(own_comma.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(own_comma.as_str(), "t = {\n    a = 1,\n    # mid\n}\n");

    let mut sole: DocumentMut = "t = {\n    # keep\n    a = 1 # drop\n    ,\n}\n".parse().unwrap();
    assert_eq!(sole.remove(&["t", "a"]).unwrap(), Some(Value::from(1)));
    assert_eq!(sole.as_str(), "t = {\n    # keep\n}\n");
    assert!(sole.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(sole.as_str(), "t = {\n    # keep\n    b = 2\n}\n");

    let mut open_c: DocumentMut = "t = { # keep\n}\n".parse().unwrap();
    assert!(open_c.set(&["t", "a"], Value::from(1)).unwrap());
    assert_eq!(open_c.as_str(), "t = { # keep\n    a = 1\n}\n");

    let mut crlf: DocumentMut = "t = {\r\n\ta = 1, # keep\r\n}\r\n".parse().unwrap();
    assert!(crlf.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(crlf.as_str(), "t = {\r\n\ta = 1, # keep\r\n\tb = 2,\r\n}\r\n");
    assert_eq!(crlf.remove(&["t", "b"]).unwrap(), Some(Value::from(2)));
    assert_eq!(crlf.as_str(), "t = {\r\n\ta = 1, # keep\r\n}\r\n");

    let mut inline_open: DocumentMut = "t = { a = 1\n}\n".parse().unwrap();
    assert!(inline_open.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(inline_open.as_str(), "t = { a = 1,\n    b = 2\n}\n");
}

#[test]
fn document_mut_root_insert_preserves_header_comments() {
    let mut single: DocumentMut = "# header\n[package]\nname = \"a\"\n".parse().unwrap();
    assert!(single.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(single.as_str(), "# header\ntitle = \"demo\"\n[package]\nname = \"a\"\n");

    let mut split: DocumentMut = "# h1\n# h2\n\n# pkg comment\n[package]\nname = \"a\"\n"
        .parse()
        .unwrap();
    assert!(split.set(&["title"], Value::from("demo")).unwrap());
    assert!(split.set(&["edition"], Value::from("2024")).unwrap());
    assert_eq!(
        split.as_str(),
        "# h1\n# h2\n\ntitle = \"demo\"\nedition = \"2024\"\n\n# pkg comment\n[package]\nname = \"a\"\n"
    );

    let mut hdr_only: DocumentMut = "# license\n".parse().unwrap();
    assert!(hdr_only.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(hdr_only.as_str(), "# license\ntitle = \"demo\"\n");

    let mut hdr_no_nl: DocumentMut = "# license".parse().unwrap();
    assert!(hdr_no_nl.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(hdr_no_nl.as_str(), "# license\ntitle = \"demo\"\n");

    let mut hdr_blank: DocumentMut = "# license\n\n".parse().unwrap();
    assert!(hdr_blank.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(hdr_blank.as_str(), "# license\n\ntitle = \"demo\"\n");

    let mut crlf: DocumentMut = "# hdr\r\n\r\n# pkg\r\n[package]\r\n".parse().unwrap();
    assert!(crlf.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(crlf.as_str(), "# hdr\r\n\r\ntitle = \"demo\"\r\n\r\n# pkg\r\n[package]\r\n");

    let mut no_hdr: DocumentMut = "\n[package]\nname = \"a\"\n".parse().unwrap();
    assert!(no_hdr.set(&["title"], Value::from("demo")).unwrap());
    assert_eq!(no_hdr.as_str(), "title = \"demo\"\n\n[package]\nname = \"a\"\n");
}
