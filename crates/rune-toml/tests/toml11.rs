//! TOML v1.1.0 conformance and strict TOML v1.0.0 compatibility tests.

use rune_toml::{
    Date, Datetime, DocumentMut, Offset, ParseOptions, Time, TomlErrorKind, TomlVersion, Value,
    parse, parse_with, to_string,
};

fn assert_v11_err(input: &str, expected: TomlErrorKind) {
    match parse(input) {
        Ok(val) => panic!("expected v1.1 error {expected:?} for {input:?}, got {val:?}"),
        Err(err) => assert_eq!(err.kind, expected, "unexpected v1.1 error for {input:?}: {err}"),
    }
}

fn assert_v10_err(input: &str, expected: TomlErrorKind) {
    match parse_with(input, ParseOptions::strict_v1_0()) {
        Ok(val) => panic!("expected v1.0 error {expected:?} for {input:?}, got {val:?}"),
        Err(err) => assert_eq!(err.kind, expected, "unexpected v1.0 error for {input:?}: {err}"),
    }
}

#[test]
fn toml11_reproduction_examples_and_defaults() {
    assert_eq!(ParseOptions::default().version, TomlVersion::V1_1);
    assert_eq!(ParseOptions::strict_v1_0().version, TomlVersion::V1_0);

    let d1 = parse("name = \"\\x41\"").unwrap();
    assert_eq!(d1.get("name").and_then(Value::as_str), Some("A"));

    let d2 = parse("label = \"A\\e\"").unwrap();
    assert_eq!(d2.get("label").and_then(Value::as_str), Some("A\u{001B}"));

    let d3 = parse("\"\\x6Frder\" = 5").unwrap();
    assert_eq!(d3.get("order").and_then(Value::as_integer), Some(5));

    let d4 = parse("start = 12:30").unwrap();
    assert_eq!(
        d4.get("start").and_then(Value::as_datetime),
        Some(Datetime {
            date: None,
            time: Some(Time {
                hour: 12,
                minute: 30,
                second: 0,
                nanosecond: 0,
            }),
            offset: None,
        })
    );

    let d5 = parse("published = 1979-05-27T07:32Z").unwrap();
    assert_eq!(
        d5.get("published").and_then(Value::as_datetime),
        Some(Datetime {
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
        })
    );
}

#[test]
fn toml11_string_escapes_keys_and_literal_preservation() {
    let doc = parse(
        "nul = \"\\x00\"\n\
         esc_hex = \"\\x1b\\x1B\\e\"\n\
         del = \"\\x7f\"\n\
         latin1 = \"\\x80\\xff\\xFF\"\n\
         followed = \"\\x410\"\n\
         mlb = \"\"\"\n\\x41\\e\\\n  \\x42\"\"\"\n\
         lit = '\\x41\\e'\n\
         mll = '''\n\\x41\\e'''\n\
         \"\\x6Frder\" = 5\n\
         a.\"\\x62\" = 7\n\
         inline = { \"\\x6B\" = \"\\e\", 'raw\\x41' = '\\e' }\n\
         [\"\\x73ec\"]\n\
         v = 1\n\
         [[\"\\x69tem\"]]\n\
         n = 2\n",
    )
    .unwrap();

    assert_eq!(doc.get("nul").and_then(Value::as_str), Some("\0"));
    assert_eq!(
        doc.get("esc_hex").and_then(Value::as_str),
        Some("\u{001B}\u{001B}\u{001B}")
    );
    assert_eq!(doc.get("del").and_then(Value::as_str), Some("\u{007F}"));
    assert_eq!(
        doc.get("latin1").and_then(Value::as_str),
        Some("\u{0080}\u{00FF}\u{00FF}")
    );
    assert_eq!(doc.get("followed").and_then(Value::as_str), Some("A0"));
    assert_eq!(doc.get("mlb").and_then(Value::as_str), Some("A\u{001B}B"));
    assert_eq!(doc.get("lit").and_then(Value::as_str), Some(r"\x41\e"));
    assert_eq!(doc.get("mll").and_then(Value::as_str), Some(r"\x41\e"));
    assert_eq!(doc.get("order").and_then(Value::as_integer), Some(5));
    assert_eq!(doc.get_path(&["a", "b"]).and_then(Value::as_integer), Some(7));
    assert_eq!(
        doc.get_path(&["inline", "k"]).and_then(Value::as_str),
        Some("\u{001B}")
    );
    assert_eq!(
        doc.get_path(&["inline", r"raw\x41"]).and_then(Value::as_str),
        Some(r"\e")
    );
    assert_eq!(
        doc.get_path(&["sec", "v"]).and_then(Value::as_integer),
        Some(1)
    );
    assert_eq!(
        doc.get("item")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|t| t.get("n"))
            .and_then(Value::as_integer),
        Some(2)
    );

    // Duplicate detection across escaped and unescaped equivalent keys.
    assert_v11_err("\"\\x6Frder\" = 5\norder = 6", TomlErrorKind::DuplicateKey);
    assert_v11_err("order = 5\n\"\\x6Frder\" = 6", TomlErrorKind::DuplicateKey);
    assert_v11_err("\"\\x6Frder\" = 5\n'order' = 6", TomlErrorKind::DuplicateKey);
    assert_v11_err("\"A\\e\" = 1\n\"A\\u001B\" = 2", TomlErrorKind::DuplicateKey);
    assert_v11_err("a.\"\\x6Frder\" = 1\na.order = 2", TomlErrorKind::DuplicateKey);
    assert_v11_err(
        "t = { \"\\x6Frder\" = 5, order = 6 }",
        TomlErrorKind::DuplicateKey,
    );
    assert_v11_err(
        "[\"\\x6Frder\"]\na = 1\n[order]\nb = 2",
        TomlErrorKind::DuplicateTable,
    );

    // Truncated and malformed escapes rejected in v1.1.
    for bad in [
        "s = \"\\x\"",
        "s = \"\\x4\"",
        "s = \"\\x4",
        "s = \"\\x4G\"",
        "s = \"\\xZZ\"",
        "s = \"\"\"\\x4\"\"\"",
        "\"\\x4\" = 1",
    ] {
        assert_v11_err(bad, TomlErrorKind::InvalidUnicodeEscape);
    }
    assert_v11_err("s = \"\\X41\"", TomlErrorKind::InvalidEscape);
    assert_v11_err("s = \"\\E\"", TomlErrorKind::InvalidEscape);
}

#[test]
fn toml11_times_with_omitted_seconds_and_invalid_rejections() {
    let doc = parse(
        "lt_min = 00:00\n\
         lt_mid = 12:30\n\
         lt_max = 23:59\n\
         ldt_upper = 1979-05-27T07:32\n\
         ldt_lower = 1979-05-27t07:32\n\
         ldt_space = 1979-05-27 07:32\n\
         odt_z = 1979-05-27T07:32Z\n\
         odt_zl = 1979-05-27t07:32z\n\
         odt_sp_z = 1979-05-27 07:32Z\n\
         odt_plus = 1979-05-27T07:32+05:30\n\
         odt_minus = 1979-05-27T07:32-07:00\n\
         odt_unk = 1979-05-27T07:32-00:00\n\
         odt_sp_off = 1979-05-27 07:32+00:00\n\
         arr = [12:30, 1979-05-27 07:32Z]\n\
         tbl = { t = 12:30, dt = 1979-05-27 07:32 }\n",
    )
    .unwrap();

    assert_eq!(
        doc.get("lt_min").and_then(Value::as_datetime).unwrap().time,
        Some(Time {
            hour: 0,
            minute: 0,
            second: 0,
            nanosecond: 0,
        })
    );
    assert_eq!(
        doc.get("lt_max").and_then(Value::as_datetime).unwrap().time,
        Some(Time {
            hour: 23,
            minute: 59,
            second: 0,
            nanosecond: 0,
        })
    );
    for key in ["ldt_upper", "ldt_lower", "ldt_space"] {
        let dt = doc.get(key).and_then(Value::as_datetime).unwrap();
        assert!(dt.is_local_datetime());
        assert_eq!(
            dt.time,
            Some(Time {
                hour: 7,
                minute: 32,
                second: 0,
                nanosecond: 0,
            })
        );
    }
    assert_eq!(
        doc.get("odt_plus").and_then(Value::as_datetime).unwrap().offset,
        Some(Offset::Custom { minutes: 330 })
    );
    assert_eq!(
        doc.get("odt_minus").and_then(Value::as_datetime).unwrap().offset,
        Some(Offset::Custom { minutes: -420 })
    );
    assert_eq!(
        doc.get("odt_unk").and_then(Value::as_datetime).unwrap().offset,
        Some(Offset::UnknownUtc)
    );
    assert_eq!(
        doc.get("odt_sp_off").and_then(Value::as_datetime).unwrap().offset,
        Some(Offset::Custom { minutes: 0 })
    );
    assert_eq!(
        doc.get("arr").and_then(Value::as_array).unwrap().len(),
        2
    );
    assert_eq!(
        doc.get_path(&["tbl", "t"])
            .and_then(Value::as_datetime)
            .unwrap()
            .to_string(),
        "12:30:00"
    );

    // FromStr on Datetime also supports TOML 1.1 omitted seconds.
    assert_eq!("12:30".parse::<Datetime>().unwrap().to_string(), "12:30:00");
    assert_eq!(
        "1979-05-27T07:32Z".parse::<Datetime>().unwrap().to_string(),
        "1979-05-27T07:32:00Z"
    );

    // Canonical writer output round-trips in strict TOML 1.0 as well.
    let rendered = to_string(&doc).unwrap();
    assert_eq!(parse_with(&rendered, ParseOptions::strict_v1_0()).unwrap(), doc);

    // Invalid hours, missing minutes, fractional seconds without seconds, and malformed offsets.
    for bad in [
        "t = 24:00",
        "t = 25:30",
        "t = 12:60",
        "t = 12:",
        "t = 12:3",
        "t = 12:30:",
        "t = 12:30:5",
        "t = 12:30.5",
        "t = 12:30Z",
        "t = 12:30+01:00",
        "dt = 1979-05-27T24:00Z",
        "dt = 1979-05-27T07:60Z",
        "dt = 1979-05-27T07:",
        "dt = 1979-05-27T07:3Z",
        "dt = 1979-05-27T7:32Z",
        "dt = 1979-05-27T07:32:Z",
        "dt = 1979-05-27T07:32.5",
        "dt = 1979-05-27T07:32.5Z",
        "dt = 1979-05-27T07:32+24:00",
        "dt = 1979-05-27T07:32+00:60",
        "dt = 1979-05-27T07:32+1:00",
        "dt = 1979-05-27T07:32+01",
        "dt = 1979-05-27T07:32+01:0",
        "dt = 1979-05-27T07:32+01:00:00",
        "dt = 1979-05-27T07:32-0700",
        "dt = 1979-05-27T07:32X",
        "dt = 1979-05-27T07:32ZZ",
        "dt = 1979-05-27 07:",
    ] {
        assert_v11_err(bad, TomlErrorKind::InvalidDatetime);
        assert_v10_err(bad, TomlErrorKind::InvalidDatetime);
    }
    assert_v11_err("t = 1:30", TomlErrorKind::InvalidNumber);
    assert_v10_err("t = 1:30", TomlErrorKind::InvalidNumber);
}

#[test]
fn strict_v10_rejects_all_v11_extensions_and_preserves_v10_stability() {
    // v1.1 escapes rejected under strict v1.0.
    for src in [
        "name = \"\\x41\"",
        "label = \"A\\e\"",
        "\"\\x6Frder\" = 5",
        "m = \"\"\"\\x41\"\"\"",
        "m = \"\"\"\\e\"\"\"",
    ] {
        assert_v10_err(src, TomlErrorKind::InvalidEscape);
    }

    // v1.1 omitted-second times rejected under strict v1.0.
    for src in [
        "start = 12:30",
        "dt = 1979-05-27T07:32",
        "dt = 1979-05-27 07:32",
        "published = 1979-05-27T07:32Z",
        "published = 1979-05-27T07:32+01:00",
    ] {
        assert_v10_err(src, TomlErrorKind::InvalidDatetime);
    }

    // v1.1 inline-table trailing commas and newlines/comments rejected under strict v1.0.
    assert_v10_err("t = { a = 1, }", TomlErrorKind::TrailingCommaInInlineTable);
    for src in [
        "t = {\n a = 1 }",
        "t = { a = 1 # c\n}",
        "t = { a = 1,\n b = 2 }",
        "t = { a = 1\n, b = 2 }",
        "t = {\n}",
        "t = { # c\n}",
    ] {
        assert_v10_err(src, TomlErrorKind::NewlineInInlineTable);
    }
    assert_v10_err("t = {\ra = 1}", TomlErrorKind::BareCarriageReturn);

    // Multiline values inside a single-line inline table remain valid in strict v1.0.
    let v10_ok = parse_with(
        "t = { a = [\n  1,\n  2,\n], b = \"\"\"\nhi\"\"\" }",
        ParseOptions::strict_v1_0(),
    )
    .unwrap();
    assert_eq!(
        v10_ok.get_path(&["t", "b"]).and_then(Value::as_str),
        Some("hi")
    );

    // Identical v1.0 values, key ordering, and error source locations across v1.0 and v1.1.
    let v10_doc = "\
first = \"alpha\"
second = 42
third = 1979-05-27T07:32:00Z
inline = { k1 = 1, k2 = 2 }

[section]
z = true
a = [1, 2, 3]
";
    let parsed_10 = parse_with(v10_doc, ParseOptions::strict_v1_0()).unwrap();
    let parsed_11 = parse(v10_doc).unwrap();
    assert_eq!(parsed_10, parsed_11);

    let err_10 = parse_with("a = 1\nb = 2\nc = 01\n", ParseOptions::strict_v1_0()).unwrap_err();
    let err_11 = parse("a = 1\nb = 2\nc = 01\n").unwrap_err();
    assert_eq!(err_10, err_11);
    assert_eq!((err_10.line, err_10.col, err_10.offset), (3, 5, 16));
}

#[test]
fn document_mut_supports_v11_and_strict_v10_options() {
    let src = "\
\"\\x6Frder\" = 5
label = \"A\\e\"
start = 12:30
published = 1979-05-27T07:32Z
";
    let mut doc = DocumentMut::parse(src).unwrap();
    assert_eq!(doc.get(&["order"]).and_then(Value::as_integer), Some(5));
    assert_eq!(doc.get(&["label"]).and_then(Value::as_str), Some("A\u{001B}"));
    assert!(doc.set(&["order"], Value::from(9)).unwrap());
    assert_eq!(
        doc.as_str(),
        "\
\"\\x6Frder\" = 9
label = \"A\\e\"
start = 12:30
published = 1979-05-27T07:32Z
"
    );

    assert_eq!(
        DocumentMut::parse_with(src, ParseOptions::strict_v1_0())
            .unwrap_err()
            .kind,
        TomlErrorKind::InvalidEscape
    );

    let mut strict = DocumentMut::parse_with(
        "t = { a = 1 }\n",
        ParseOptions::strict_v1_0(),
    )
    .unwrap();
    assert!(strict.set(&["t", "b"], Value::from(2)).unwrap());
    assert_eq!(strict.as_str(), "t = { a = 1, b = 2 }\n");
}

#[test]
fn leading_utf8_bom_rejected_independently_of_version() {
    let with_bom = "\u{FEFF}name = \"demo\"\n";
    let err_11 = parse(with_bom).unwrap_err();
    let err_10 = parse_with(with_bom, ParseOptions::strict_v1_0()).unwrap_err();
    assert_eq!(err_11.kind, TomlErrorKind::ExpectedKey);
    assert_eq!(err_11, err_10);
    assert_eq!((err_11.line, err_11.col, err_11.offset), (1, 1, 0));

    let stripped = with_bom.strip_prefix('\u{FEFF}').unwrap_or(with_bom);
    assert_eq!(
        parse(stripped).unwrap().get("name").and_then(Value::as_str),
        Some("demo")
    );
    assert_eq!(
        parse_with(stripped, ParseOptions::strict_v1_0())
            .unwrap()
            .get("name")
            .and_then(Value::as_str),
        Some("demo")
    );
}
