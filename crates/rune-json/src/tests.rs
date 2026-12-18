use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use crate::{
    JsonErrorKind, ParseOptions, Tape, Value, json, parse_into_with, parse_owned_with, parse_with,
    to_string, to_string_pretty,
};

mod key_mod {
    pub const NAME: &str = "from_path";
}

#[test]
fn index_str_and_usize_and_chaining() {
    let value = json!({
        "a": [
            { "b": "hit", "n": 10 },
            null,
            [true, false],
        ],
        "dup": 1,
        "dup": 2,
    });

    assert_eq!(value["a"][0]["b"], Value::from("hit"));
    assert_eq!(value["a"][0]["n"], Value::Int(10));
    assert_eq!(value["a"][1], Value::Null);
    assert_eq!(value["a"][2][0], Value::Bool(true));
    assert_eq!(value["a"][2][1], Value::Bool(false));
    assert_eq!(value["dup"], Value::Int(2));

    // Missing keys, out-of-bounds indices, and deep chains resolve to `Value::Null`.
    assert_eq!(value["a"][0]["missing"], Value::Null);
    assert_eq!(value["missing"]["deeper"][0], Value::Null);
    assert_eq!(value["a"][99], Value::Null);
    assert_eq!(value["a"][99]["x"][3], Value::Null);

    // Mismatched container and scalar indexing resolves to `Value::Null`.
    assert_eq!(value[0], Value::Null);
    assert_eq!(value["a"]["not_an_index"], Value::Null);
    let scalars = [
        Value::Null,
        Value::Bool(true),
        Value::Int(-1),
        Value::Uint(u64::MAX),
        Value::Float(1.5),
        Value::from("text"),
    ];
    for scalar in &scalars {
        assert_eq!(scalar["k"], Value::Null);
        assert_eq!(scalar[0], Value::Null);
        assert!(core::ptr::eq(&scalar["k"], &scalar[0]));
    }

    // All missing lookups borrow the same static `NULL` sentinel.
    assert!(core::ptr::eq(&value["missing_a"], &value["missing_b"]));
    assert!(core::ptr::eq(&value["missing_a"], &value["a"][99]));

    // Inherent `Value::index` remains callable alongside `core::ops::Index<usize>`.
    assert_eq!(
        value["a"].index(0).and_then(|v| v.get("n")),
        Some(&Value::Int(10))
    );
    assert_eq!(value["a"].index(99), None);
}

#[test]
fn from_conversions_cover_all_supported_types() {
    assert_eq!(Value::from(true), Value::Bool(true));
    assert_eq!(Value::from(false), Value::Bool(false));
    assert_eq!(Value::from(-5_i32), Value::Int(-5));
    assert_eq!(Value::from(i64::MIN), Value::Int(i64::MIN));
    assert_eq!(Value::from(7_u32), Value::Int(7));
    assert_eq!(Value::from(42_u64), Value::Int(42));
    assert_eq!(Value::from(u64::MAX), Value::Uint(u64::MAX));
    assert_eq!(Value::from(0_usize), Value::Int(0));
    assert_eq!(Value::from(9_usize), Value::Int(9));
    assert_eq!(Value::from(usize::MAX).as_u64(), Some(usize::MAX as u64));
    #[cfg(target_pointer_width = "64")]
    assert_eq!(Value::from(usize::MAX), Value::Uint(u64::MAX));
    assert_eq!(Value::from(2.25_f64), Value::Float(2.25));
    assert_eq!(Value::from("slice"), Value::String(String::from("slice")));
    assert_eq!(
        Value::from(String::from("owned")),
        Value::String(String::from("owned"))
    );

    assert_eq!(Value::from(Some(11_i32)), Value::Int(11));
    assert_eq!(Value::from(Some("ok")), Value::from("ok"));
    assert_eq!(Value::from(None::<i32>), Value::Null);
    assert_eq!(Value::from(None::<Value>), Value::Null);
    assert_eq!(Value::from(Some(None::<i32>)), Value::Null);

    assert_eq!(
        Value::from(vec![1_i32, 2, 3]),
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])
    );
    assert_eq!(
        Value::from(vec!["x", "y"]),
        Value::Array(vec![Value::from("x"), Value::from("y")])
    );
    assert_eq!(
        Value::from(vec![Some(1_i32), None]),
        Value::Array(vec![Value::Int(1), Value::Null])
    );
    assert_eq!(
        Value::from(vec![Value::Null, Value::Bool(true)]),
        Value::Array(vec![Value::Null, Value::Bool(true)])
    );
    assert_eq!(Value::from(Vec::<Value>::new()), Value::Array(Vec::new()));
    assert_eq!(
        Value::from(vec![(String::from("k"), Value::Int(1))]),
        Value::Object(vec![(String::from("k"), Value::Int(1))])
    );
    assert_eq!(
        Value::from(Vec::<(String, Value)>::new()),
        Value::Object(Vec::new())
    );
}

#[test]
fn to_string_pretty_matches_serde_json_formatting() {
    let scalar_cases = [
        (Value::Null, "null"),
        (Value::Bool(true), "true"),
        (Value::Bool(false), "false"),
        (Value::Int(0), "0"),
        (Value::Int(-42), "-42"),
        (Value::Uint(u64::MAX), "18446744073709551615"),
        (Value::Float(1.5), "1.5"),
        (Value::from("hi"), "\"hi\""),
        (
            Value::from("a\"b\\c\nd\te\u{0001}"),
            "\"a\\\"b\\\\c\\nd\\te\\u0001\"",
        ),
        (json!([]), "[]"),
        (json!({}), "{}"),
    ];
    for (value, expected) in &scalar_cases {
        assert_eq!(to_string_pretty(value).unwrap(), *expected);
        assert_eq!(value.to_string_pretty().unwrap(), *expected);
    }

    let nested = json!({
        "z": 1,
        "a": [
            true,
            null,
            [],
            {},
            {
                "inner": "ok",
                "nums": [1, 2.5],
            },
        ],
        "empty_arr": [],
        "empty_obj": {},
    });
    let expected = "\
{
  \"z\": 1,
  \"a\": [
    true,
    null,
    [],
    {},
    {
      \"inner\": \"ok\",
      \"nums\": [
        1,
        2.5
      ]
    }
  ],
  \"empty_arr\": [],
  \"empty_obj\": {}
}";
    assert_eq!(to_string_pretty(&nested).unwrap(), expected);
    assert_eq!(nested.to_string_pretty().unwrap(), expected);

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let wrapped = json!({ "bad": bad });
        assert_eq!(
            to_string_pretty(&wrapped).unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
        assert_eq!(
            wrapped.to_string_pretty().unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
    }

    // Exceed the 128-level inline `ContainerStack` to exercise overflow iteratively.
    const DEPTH: usize = 200;
    let mut deep = Value::Int(7);
    for _ in 0..DEPTH {
        deep = Value::Array(vec![deep]);
    }
    let pretty = deep.to_string_pretty().unwrap();
    let reparsed = parse_owned_with(&pretty, ParseOptions::new().max_depth(DEPTH)).unwrap();
    assert_eq!(reparsed, deep);
}

#[test]
fn json_macro_literals_nesting_trailing_commas_and_expressions() {
    assert_eq!(json!(null), Value::Null);
    assert_eq!(json!(true), Value::Bool(true));
    assert_eq!(json!(false), Value::Bool(false));
    assert_eq!(json!(0), Value::Int(0));
    assert_eq!(json!(-7), Value::Int(-7));
    assert_eq!(json!(42_i64), Value::Int(42));
    assert_eq!(json!(u64::MAX), Value::Uint(u64::MAX));
    assert_eq!(json!(9_usize), Value::Int(9));
    assert_eq!(json!(1.5), Value::Float(1.5));
    assert_eq!(json!("hello"), Value::from("hello"));
    assert_eq!(json!([]), Value::Array(Vec::new()));
    assert_eq!(json!({}), Value::Object(Vec::new()));

    // Trailing commas across every special JSON token in arrays.
    assert_eq!(json!([null,]), Value::Array(vec![Value::Null]));
    assert_eq!(json!([true,]), Value::Array(vec![Value::Bool(true)]));
    assert_eq!(json!([false,]), Value::Array(vec![Value::Bool(false)]));
    assert_eq!(json!([[],]), Value::Array(vec![Value::Array(Vec::new())]));
    assert_eq!(json!([{},]), Value::Array(vec![Value::Object(Vec::new())]));
    assert_eq!(json!([0.5, 0.0, 1.0, null]), json!([0.5, 0.0, 1.0, null,]));
    assert_eq!(
        json!([null, true, false, [1], {"k": 2}, "end"]),
        json!([null, true, false, [1,], {"k": 2,}, "end",])
    );

    // Trailing commas and dynamic expressions for object keys and values.
    let str_key = "by_slice";
    let owned_key = String::from("by_owned");
    let cloned_key = String::from("by_clone");
    let ref_key = String::from("by_ref");
    let idx = 3_usize;
    let existing = json!({ "nested": [1, 2] });
    let opt_some = Some(5_usize);
    let opt_none: Option<i32> = None;
    let items = vec!["p", "q"];

    let obj = json!({
        "lit": 1 + 2,
        str_key: "ab".len(),
        owned_key: opt_some,
        cloned_key.clone(): opt_none,
        &ref_key: items,
        format!("k_{idx}"): existing,
        key_mod::NAME: [10, 20][1],
        if idx == 3 { "cond_yes" } else { "cond_no" }: if idx == 3 { "y" } else { "n" },
        "t_expr": true.then_some(7),
        "f_expr": false.then_some(7),
        "nil": null,
        "yes": true,
        "no": false,
        "arr": [],
        "map": {},
    });

    assert_eq!(obj["lit"], Value::Int(3));
    assert_eq!(obj["by_slice"], Value::Int(2));
    assert_eq!(obj["by_owned"], Value::Int(5));
    assert_eq!(obj[cloned_key.as_str()], Value::Null);
    assert_eq!(obj[ref_key.as_str()], json!(["p", "q"]));
    assert_eq!(obj["k_3"]["nested"][1], Value::Int(2));
    assert_eq!(obj["from_path"], Value::Int(20));
    assert_eq!(obj["cond_yes"], Value::from("y"));
    assert_eq!(obj["t_expr"], Value::Int(7));
    assert_eq!(obj["f_expr"], Value::Null);
    assert_eq!(obj["nil"], Value::Null);
    assert_eq!(obj["yes"], Value::Bool(true));
    assert_eq!(obj["no"], Value::Bool(false));
    assert_eq!(obj["arr"], Value::Array(Vec::new()));
    assert_eq!(obj["map"], Value::Object(Vec::new()));

    // Single-entry objects without trailing commas for each special value form.
    assert_eq!(json!({"a": null})["a"], Value::Null);
    assert_eq!(json!({"a": true})["a"], Value::Bool(true));
    assert_eq!(json!({"a": false})["a"], Value::Bool(false));
    assert_eq!(json!({"a": [1]})["a"][0], Value::Int(1));
    assert_eq!(json!({"a": {"b": 2}})["a"]["b"], Value::Int(2));

    // Insertion order and duplicate-key entries are preserved.
    let ordered = json!({ "b": 1, "a": 2, "b": 3 });
    let entries = ordered.as_object().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].0, "b");
    assert_eq!(entries[1].0, "a");
    assert_eq!(entries[2].0, "b");
    assert_eq!(ordered["b"], Value::Int(3));

    // Expressions beginning with `true`/`false` inside arrays bypass literal arms.
    assert_eq!(
        json!([true.then_some(4), false.then_some(4)]),
        Value::Array(vec![Value::Int(4), Value::Null])
    );
    assert_eq!(json!(true.then_some(8)), Value::Int(8));
    assert_eq!(json!(false.then_some(8)), Value::Null);
}

#[test]
fn value_drop_cleans_up_macro_and_deep_values() {
    let mut deep = json!({ "leaf": [1, true, null, "ok"] });
    for i in 0..5_000_usize {
        deep = if i % 2 == 0 {
            json!([deep])
        } else {
            json!({ "n": deep })
        };
    }
    assert!(deep["n"][0].is_object());
    assert!(deep["missing"].is_null());
    drop(deep);
}

#[test]
fn max_values_enforced_across_parse_entrypoints() {
    const CUSTOM_OPTS: ParseOptions = ParseOptions::new().max_values(3);
    assert_eq!(ParseOptions::new().max_values, usize::MAX);
    assert_eq!(ParseOptions::default().max_values, usize::MAX);
    assert_eq!(CUSTOM_OPTS.max_values, 3);
    assert_eq!(
        ParseOptions {
            max_values: 3,
            ..ParseOptions::new()
        },
        CUSTOM_OPTS
    );

    // Limit 0 rejects every valid value at byte 0, while syntax errors still surface.
    let zero = ParseOptions::new().max_values(0);
    for sample in ["null", "true", "false", "0", "\"a\"", "[]", "{}"] {
        let err = parse_with(sample, zero).unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::MaxValuesExceeded, "{sample}");
        assert_eq!(err.offset, 0, "{sample}");
        assert_eq!(err.line, 1, "{sample}");
        assert_eq!(err.col, 1, "{sample}");
        assert_eq!(
            parse_owned_with(sample, zero).unwrap_err().kind,
            JsonErrorKind::MaxValuesExceeded,
            "{sample}"
        );
    }
    assert_eq!(
        parse_with("", zero).unwrap_err().kind,
        JsonErrorKind::UnexpectedEof
    );
    assert_eq!(
        parse_with("x", zero).unwrap_err().kind,
        JsonErrorKind::ExpectedValue
    );

    // Exact count succeeds; limit - 1 fails with `MaxValuesExceeded`.
    // Object keys are not counted separately from their values.
    let cases = [
        ("null", 1usize),
        ("42", 1),
        ("[]", 1),
        ("{}", 1),
        ("[1, 2]", 3),
        (r#"{"a": 1, "b": 2}"#, 3),
        (
            r#"{"a": [1, {"b": true, "c": "s", "d": null, "e": false}]}"#,
            8,
        ),
    ];
    for (src, exact) in cases {
        let ok_opts = ParseOptions::new().max_values(exact);
        assert!(parse_with(src, ok_opts).is_ok(), "{src} @ {exact}");
        assert!(parse_owned_with(src, ok_opts).is_ok(), "{src} @ {exact}");

        let fail_opts = ParseOptions::new().max_values(exact - 1);
        assert_eq!(
            parse_with(src, fail_opts).unwrap_err().kind,
            JsonErrorKind::MaxValuesExceeded,
            "{src} @ {}",
            exact - 1
        );
        assert_eq!(
            parse_owned_with(src, fail_opts).unwrap_err().kind,
            JsonErrorKind::MaxValuesExceeded,
            "{src} @ {}",
            exact - 1
        );
    }

    // Error offset, line, column, and Display text point at the offending value.
    let multiline = "{\n  \"a\": 1,\n  \"b\": 2\n}";
    let err = parse_with(multiline, ParseOptions::new().max_values(2)).unwrap_err();
    assert_eq!(err.kind, JsonErrorKind::MaxValuesExceeded);
    assert_eq!(err.line, 3);
    assert_eq!(err.col, 8);
    assert_eq!(multiline.as_bytes()[err.offset], b'2');
    assert_eq!(err.kind.to_string(), "maximum JSON value count exceeded");
    assert!(format!("{err}").contains("line 3, column 8"));

    // Limit applies equally across all value kinds at limit + 1.
    for extra in ["null", "true", "false", "1", "\"s\"", "[]", "{}"] {
        let src = format!("[{extra}]");
        let err = parse_owned_with(&src, ParseOptions::new().max_values(1)).unwrap_err();
        assert_eq!(err.kind, JsonErrorKind::MaxValuesExceeded, "{src}");
        assert_eq!(err.offset, 1, "{src}");
    }

    // Trailing comma / missing value at the exact limit still reports `ExpectedValue`.
    assert_eq!(
        parse_with("[1,]", ParseOptions::new().max_values(2))
            .unwrap_err()
            .kind,
        JsonErrorKind::ExpectedValue
    );
    assert_eq!(
        parse_with(r#"{"a":}"#, ParseOptions::new().max_values(1))
            .unwrap_err()
            .kind,
        JsonErrorKind::ExpectedValue
    );

    // Value count is checked before nesting depth when both limits are hit together.
    assert_eq!(
        parse_with("[[]]", ParseOptions::new().max_values(1).max_depth(1))
            .unwrap_err()
            .kind,
        JsonErrorKind::MaxValuesExceeded
    );
    assert_eq!(
        parse_with("[[]]", ParseOptions::new().max_values(2).max_depth(1))
            .unwrap_err()
            .kind,
        JsonErrorKind::MaxDepthExceeded
    );

    // `Tape` is cleared on failure and resets its value counter on reuse.
    let mut tape = Tape::new();
    assert!(parse_into_with(&mut tape, "[1, 2]", CUSTOM_OPTS).is_ok());
    assert_eq!(
        parse_into_with(&mut tape, "[1, 2, 3]", CUSTOM_OPTS)
            .unwrap_err()
            .kind,
        JsonErrorKind::MaxValuesExceeded
    );
    assert!(tape.is_empty());
    let reused = tape.parse_with("[10, 20]", CUSTOM_OPTS).unwrap();
    assert_eq!(reused.len(), 2);
}

#[test]
fn value_take_replaces_with_null() {
    let samples = [
        Value::Null,
        Value::Bool(true),
        Value::Int(-9),
        Value::Uint(u64::MAX),
        Value::Float(3.25),
        Value::from("payload"),
        json!([1, 2]),
        json!({ "k": "v" }),
    ];
    for expected in samples {
        let mut slot = expected.clone();
        let taken = slot.take();
        assert_eq!(taken, expected);
        assert_eq!(slot, Value::Null);
        assert_eq!(slot.take(), Value::Null);
    }

    let mut doc = json!({ "items": ["first", "second"], "meta": { "id": 7 } });
    assert_eq!(doc["items"][1].take(), Value::from("second"));
    assert_eq!(doc["items"][1], Value::Null);
    assert_eq!(doc["meta"].take(), json!({ "id": 7 }));
    assert_eq!(doc["meta"], Value::Null);
}

#[test]
fn value_remove_preserves_order_and_drops_duplicates() {
    let mut obj = json!({ "a": 1, "b": 2, "c": 3, "b": 4, "d": 5 });
    assert_eq!(obj.remove("missing"), None);
    assert_eq!(obj.remove("b"), Some(Value::Int(4)));
    assert_eq!(obj.get("b"), None);
    assert_eq!(obj, json!({ "a": 1, "c": 3, "d": 5 }));
    assert_eq!(obj.remove("a"), Some(Value::Int(1)));
    assert_eq!(obj, json!({ "c": 3, "d": 5 }));

    for mut non_obj in [
        Value::Null,
        Value::Bool(false),
        Value::Int(1),
        Value::Uint(u64::MAX),
        Value::Float(1.5),
        Value::from("s"),
        json!([1, 2]),
    ] {
        let before = non_obj.clone();
        assert_eq!(non_obj.remove("k"), None);
        assert_eq!(non_obj, before);
    }
}

#[test]
fn index_mut_str_and_usize_semantics() {
    // Updating existing and inserting new keys preserves insertion order.
    let mut obj = json!({ "a": 1, "b": 2 });
    obj["a"] = Value::Int(10);
    obj["c"] = Value::from("added");
    let _ = &mut obj["d"];
    assert_eq!(obj, json!({ "a": 10, "b": 2, "c": "added", "d": null }));

    // Duplicate keys update the last matching entry (matching `get` / `get_mut`).
    let mut dup = json!({ "k": 1, "other": 2, "k": 3 });
    dup["k"] = Value::Int(99);
    assert_eq!(dup["k"], Value::Int(99));
    assert_eq!(dup.as_object().unwrap().len(), 3);
    assert_eq!(dup.as_object().unwrap()[0].1, Value::Int(1));
    assert_eq!(dup.as_object().unwrap()[2].1, Value::Int(99));

    // Indexing `Null` with `&str` promotes it to `Object`, including chained paths.
    let mut root = Value::Null;
    root["a"]["b"]["c"] = Value::from(42_i32);
    assert_eq!(root, json!({ "a": { "b": { "c": 42 } } }));

    // Array indexing mutates in place and chains with `&str` indexing.
    let mut doc = json!({ "items": [{ "name": "old" }, { "name": "keep" }] });
    doc["items"][0]["name"] = Value::from("new");
    doc["items"][1]["extra"] = Value::Bool(true);
    assert_eq!(
        doc,
        json!({ "items": [{ "name": "new" }, { "name": "keep", "extra": true }] })
    );

    // Inherent `Value::index_mut` remains callable alongside `core::ops::IndexMut<usize>`.
    if let Some(slot) = doc["items"].index_mut(0) {
        slot["flag"] = Value::Int(1);
    }
    assert_eq!(doc["items"][0]["flag"], Value::Int(1));
    assert_eq!(doc["items"].index_mut(9), None);
}

#[test]
#[should_panic(expected = "cannot access key \"k\" in JSON array")]
fn index_mut_str_panics_on_array() {
    let mut v = json!([1, 2]);
    let _ = &mut v["k"];
}

#[test]
#[should_panic(expected = "cannot access key \"k\" in JSON bool")]
fn index_mut_str_panics_on_bool() {
    let mut v = Value::Bool(true);
    let _ = &mut v["k"];
}

#[test]
#[should_panic(expected = "cannot access key \"k\" in JSON number")]
fn index_mut_str_panics_on_number() {
    let mut v = Value::Int(7);
    let _ = &mut v["k"];
}

#[test]
#[should_panic(expected = "cannot access key \"k\" in JSON string")]
fn index_mut_str_panics_on_string() {
    let mut v = Value::from("hi");
    let _ = &mut v["k"];
}

#[test]
#[should_panic(expected = "index out of bounds")]
fn index_mut_usize_panics_out_of_bounds() {
    let mut v = json!([1, 2]);
    let _ = &mut v[2];
}

#[test]
#[should_panic(expected = "cannot access index 0 in JSON null")]
fn index_mut_usize_panics_on_null() {
    let mut v = Value::Null;
    let _ = &mut v[0];
}

#[test]
#[should_panic(expected = "cannot access index 0 in JSON object")]
fn index_mut_usize_panics_on_object() {
    let mut v = json!({ "0": 1 });
    let _ = &mut v[0];
}

#[test]
#[should_panic(expected = "cannot access index 0 in JSON string")]
fn index_mut_usize_panics_on_string() {
    let mut v = Value::from("abc");
    let _ = &mut v[0];
}

#[test]
fn display_formats_compact_json_and_maps_non_finite_to_null() {
    let cases = [
        (Value::Null, "null"),
        (Value::Bool(true), "true"),
        (Value::Bool(false), "false"),
        (Value::Int(0), "0"),
        (Value::Int(-42), "-42"),
        (Value::Int(i64::MIN), "-9223372036854775808"),
        (Value::Int(i64::MAX), "9223372036854775807"),
        (Value::Uint(0), "0"),
        (Value::Uint(u64::MAX), "18446744073709551615"),
        (Value::Float(0.0), "0.0"),
        (Value::Float(-0.0), "-0.0"),
        (Value::Float(1.5), "1.5"),
        (Value::Float(2.0), "2.0"),
        (Value::from(""), r#""""#),
        (Value::from("hi"), r#""hi""#),
        (
            Value::from("a\"b\\c\nd\te\u{0008}\u{000c}\r\u{0001}"),
            r#""a\"b\\c\nd\te\b\f\r\u0001""#,
        ),
        (json!([]), "[]"),
        (json!({}), "{}"),
        (
            json!({ "z": 1, "a\"k": [true, null, [], {}, "x\\y"] }),
            r#"{"z":1,"a\"k":[true,null,[],{},"x\\y"]}"#,
        ),
    ];
    for (value, expected) in &cases {
        assert_eq!(value.to_string(), *expected);
        assert_eq!(format!("{value}"), *expected);
        assert_eq!(to_string(value).unwrap(), *expected);
    }

    // Scientific-notation floats match `to_string` exactly.
    for value in [Value::Float(1e-6), Value::Float(1e22)] {
        assert_eq!(value.to_string(), to_string(&value).unwrap());
    }

    // Non-finite floats format as `null` via `Display`, while `to_string` stays strict.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let scalar = Value::Float(bad);
        assert_eq!(scalar.to_string(), "null");
        assert_eq!(
            to_string(&scalar).unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
        let wrapped = json!({ "bad": bad, "list": [1, bad] });
        assert_eq!(wrapped.to_string(), r#"{"bad":null,"list":[1,null]}"#);
        assert_eq!(
            to_string(&wrapped).unwrap_err().kind,
            JsonErrorKind::NonFiniteFloat
        );
    }

    // Deep nesting formats iteratively without overflowing the call stack.
    let mut deep = Value::Int(7);
    for i in 0..250_usize {
        deep = if i % 2 == 0 {
            Value::Array(vec![deep])
        } else {
            Value::Object(vec![(String::from("k"), deep)])
        };
    }
    assert_eq!(deep.to_string(), to_string(&deep).unwrap());

    // Formatter errors propagate cleanly.
    struct FailAfter(usize);
    impl fmt::Write for FailAfter {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            if s.len() > self.0 {
                return Err(fmt::Error);
            }
            self.0 -= s.len();
            Ok(())
        }
    }
    let mut limited = FailAfter(3);
    assert!(write!(&mut limited, "{}", json!({ "key": "value" })).is_err());
}

#[test]
fn scalar_partial_eq_both_sides_and_cross_sign() {
    let s = Value::from("button");
    let slice: &str = "button";
    let owned = String::from("button");
    assert!(s == *slice && *slice == s);
    assert!(s == "button" && "button" == s);
    assert!(s == owned && owned == s);
    let s_ref: &Value = &s;
    assert!(s_ref == "button" && "button" == s_ref);
    assert!(s != "link" && "link" != s);
    assert!(Value::Null != "null" && "null" != Value::Null);

    let t = Value::Bool(true);
    assert!(t == true && true == t);
    assert!(t != false && false != t);
    assert!(Value::Int(1) != true && true != Value::Int(1));
    assert!(Value::Null != false && false != Value::Null);

    let one = Value::Int(1);
    assert!(one == 1_i32 && 1_i32 == one);
    assert!(one == 1_i64 && 1_i64 == one);
    assert!(one == 1_isize && 1_isize == one);
    assert!(one == 1_u32 && 1_u32 == one);
    assert!(one == 1_u64 && 1_u64 == one);
    assert!(one == 1_usize && 1_usize == one);

    let neg = Value::Int(-1);
    assert!(neg == -1_i32 && -1_i32 == neg);
    assert!(neg == -1_i64 && -1_i64 == neg);
    assert!(neg == -1_isize && -1_isize == neg);
    assert!(neg != 1_u64 && 1_u64 != neg);
    assert!(neg != u64::MAX && u64::MAX != neg);

    let uint_one = Value::Uint(1);
    assert!(uint_one == 1_i32 && 1_i32 == uint_one);
    assert!(uint_one == 1_i64 && 1_i64 == uint_one);
    assert!(uint_one == 1_isize && 1_isize == uint_one);
    assert!(uint_one == 1_u32 && 1_u32 == uint_one);
    assert!(uint_one == 1_u64 && 1_u64 == uint_one);
    assert!(uint_one == 1_usize && 1_usize == uint_one);

    let max_u = Value::Uint(u64::MAX);
    assert!(max_u == u64::MAX && u64::MAX == max_u);
    assert!(max_u != -1_i64 && -1_i64 != max_u);
    assert!(max_u != i64::MAX && i64::MAX != max_u);

    let max_i = Value::Int(i64::MAX);
    let max_i_u64 = i64::MAX as u64;
    assert!(max_i == max_i_u64 && max_i_u64 == max_i);

    let flt = Value::Float(1.0);
    assert!(flt == 1.0_f32 && 1.0_f32 == flt);
    assert!(flt == 1.0_f64 && 1.0_f64 == flt);
    assert!(flt != 1_i32 && 1_i32 != flt);
    assert!(flt != 1_u64 && 1_u64 != flt);
    assert!(one != 1.0_f32 && 1.0_f32 != one);
    assert!(one != 1.0_f64 && 1.0_f64 != one);
    assert!(uint_one != 1.0_f32 && 1.0_f32 != uint_one);
    assert!(uint_one != 1.0_f64 && 1.0_f64 != uint_one);
    assert!(Value::Int(16_777_217) != 16_777_216_f32 && 16_777_216_f32 != Value::Int(16_777_217));
    assert!(Value::Float(f64::MAX) != f32::INFINITY && f32::INFINITY != Value::Float(f64::MAX));
    assert!(Value::Float(0.1_f64) != 0.1_f32 && 0.1_f32 != Value::Float(0.1_f64));
    assert!(Value::from(0.1_f32) == 0.1_f32 && 0.1_f32 == Value::from(0.1_f32));
    assert!(Value::Float(-0.0) == 0.0_f64 && 0.0_f64 == Value::Float(-0.0));
    assert!(Value::Float(f64::NAN) != f64::NAN && f64::NAN != Value::Float(f64::NAN));
    assert!(Value::Float(f64::NAN) != f32::NAN && f32::NAN != Value::Float(f64::NAN));
    assert!(Value::Null != 0.0_f64 && Value::Null != 0_i32);

    let obj = json!({ "role": "button", "position": 1, "open": true });
    assert!(obj["role"] == "button" && obj["position"] == 1 && obj["open"] == true);
}

#[test]
fn additional_from_conversions() {
    assert_eq!(Value::from(1.5_f32), Value::Float(1.5));
    let nan_f32 = Value::from(f32::NAN);
    assert!(nan_f32.as_f64().is_some_and(f64::is_nan));
    assert_eq!(
        to_string(&nan_f32).unwrap_err().kind,
        JsonErrorKind::NonFiniteFloat
    );

    assert_eq!(Value::from(i8::MIN), Value::Int(-128));
    assert_eq!(Value::from(i16::MAX), Value::Int(32_767));
    assert_eq!(Value::from(-3_isize), Value::Int(-3));
    assert_eq!(Value::from(u8::MAX), Value::Int(255));
    assert_eq!(Value::from(u16::MAX), Value::Int(65_535));

    assert_eq!(
        Value::from([1_i32, 2, 3]),
        Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3)])
    );
    assert_eq!(Value::from([0_u32; 0]), Value::Array(Vec::new()));
    let slice: &[&str] = &["a", "b"];
    assert_eq!(
        Value::from(slice),
        Value::Array(vec![Value::from("a"), Value::from("b")])
    );
    let vec_str = vec![String::from("x"), String::from("y")];
    assert_eq!(
        Value::from(&vec_str),
        Value::Array(vec![Value::from("x"), Value::from("y")])
    );
    let owned = String::from("name");
    let str_ref = "ref";
    assert_eq!(Value::from(&owned), Value::from("name"));
    assert_eq!(Value::from(&str_ref), Value::from("ref"));
    assert_eq!(
        Value::from(Cow::Borrowed("borrowed")),
        Value::from("borrowed")
    );
    assert_eq!(
        Value::from(Cow::Owned(String::from("owned"))),
        Value::from("owned")
    );
    let orig = json!({ "a": [1, 2] });
    assert_eq!(Value::from(&orig), orig);

    let b = true;
    let ri32 = -4_i32;
    let ri64 = -5_i64;
    let ru32 = 6_u32;
    let ru64 = u64::MAX;
    let rusize = 8_usize;
    let rf32 = 2.5_f32;
    let rf64 = 3.5_f64;
    assert_eq!(Value::from(&b), Value::Bool(true));
    assert_eq!(Value::from(&ri32), Value::Int(-4));
    assert_eq!(Value::from(&ri64), Value::Int(-5));
    assert_eq!(Value::from(&ru32), Value::Int(6));
    assert_eq!(Value::from(&ru64), Value::Uint(u64::MAX));
    assert_eq!(Value::from(&rusize), Value::Int(8));
    assert_eq!(Value::from(&rf32), Value::Float(2.5));
    assert_eq!(Value::from(&rf64), Value::Float(3.5));

    let rect = [1.0_f64, 2.0];
    let built = json!({ "name": &owned, "ext": &vec_str, "rect": rect, "scale": 2.0_f32 });
    assert_eq!(built["name"], "name");
    assert_eq!(built["ext"], json!(["x", "y"]));
    assert_eq!(built["rect"], json!([1.0, 2.0]));
    assert_eq!(built["scale"], 2.0_f32);
}

#[test]
fn value_convenience_predicates_and_into_array() {
    const fn check_const(v: &Value) -> bool {
        v.is_string() || v.is_boolean() || v.is_f64()
    }
    assert!(!check_const(&Value::Null));
    assert!(check_const(&Value::Bool(false)));
    assert!(check_const(&Value::Float(1.0)));

    let cases = [
        // (value, is_string, is_boolean, is_i64, is_u64, is_f64)
        (Value::Null, false, false, false, false, false),
        (Value::Bool(true), false, true, false, false, false),
        (Value::Bool(false), false, true, false, false, false),
        (Value::Int(-1), false, false, true, false, false),
        (Value::Int(0), false, false, true, true, false),
        (Value::Int(i64::MAX), false, false, true, true, false),
        (Value::Uint(0), false, false, true, true, false),
        (
            Value::Uint(i64::MAX as u64),
            false,
            false,
            true,
            true,
            false,
        ),
        (
            Value::Uint(i64::MAX as u64 + 1),
            false,
            false,
            false,
            true,
            false,
        ),
        (Value::Uint(u64::MAX), false, false, false, true, false),
        (Value::Float(1.0), false, false, false, false, true),
        (Value::Float(f64::NAN), false, false, false, false, true),
        (Value::from("s"), true, false, false, false, false),
        (json!([]), false, false, false, false, false),
        (json!({}), false, false, false, false, false),
    ];
    for (value, is_s, is_b, is_i, is_u, is_f) in &cases {
        assert_eq!(value.is_string(), *is_s, "{value:?}");
        assert_eq!(value.is_boolean(), *is_b, "{value:?}");
        assert_eq!(value.is_i64(), *is_i, "{value:?}");
        assert_eq!(value.is_u64(), *is_u, "{value:?}");
        assert_eq!(value.is_f64(), *is_f, "{value:?}");
    }

    assert_eq!(json!([]).into_array(), Some(Vec::new()));
    assert_eq!(
        json!([1, "two", null]).into_array(),
        Some(vec![Value::Int(1), Value::from("two"), Value::Null])
    );
    for non_array in [
        Value::Null,
        Value::Bool(true),
        Value::Int(1),
        Value::Uint(1),
        Value::Float(1.0),
        Value::from("a"),
        json!({ "a": 1 }),
    ] {
        assert_eq!(non_array.into_array(), None);
    }
}

#[test]
fn clear_and_take_buffers_preserves_capacities_after_parse_and_error() {
    let mut tape = Tape::new();
    let root = tape
        .parse(r#"{"k":"hello\nworld","n":123456789012345}"#)
        .unwrap();
    assert_eq!(
        root.get("k").and_then(crate::Node::as_str),
        Some("hello\nworld")
    );
    assert_eq!(
        root.get("n").and_then(crate::Node::as_u64),
        Some(123_456_789_012_345)
    );
    let word_cap = tape.word_capacity();
    let arena_cap = tape.arena_capacity();
    assert!(word_cap >= tape.len());
    assert!(arena_cap >= "hello\nworld".len());
    let (words, arena) = tape.clear_and_take_buffers();
    assert!(tape.is_empty());
    assert_eq!(tape.word_capacity(), 0);
    assert_eq!(tape.arena_len(), 0);
    assert_eq!(tape.arena_capacity(), 0);
    assert_eq!(words.capacity(), word_cap);
    assert!(words.contains(&123_456_789_012_345));
    assert_eq!(arena.capacity(), arena_cap);
    assert_eq!(arena, "hello\nworld");

    let mut failing = Tape::with_capacity(16, 64);
    assert!(failing.parse(r#"{"n":987654321,"k":"secret\n"#).is_err());
    assert!(failing.is_empty());
    assert_eq!(failing.arena_len(), 0);
    let (failing_words, failing_arena) = failing.clear_and_take_buffers();
    assert_eq!(failing.word_capacity(), 0);
    assert_eq!(failing.arena_capacity(), 0);
    assert!(failing_words.capacity() >= 16);
    assert!(failing_arena.capacity() >= 64);
}
