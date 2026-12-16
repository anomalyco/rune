use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{JsonErrorKind, ParseOptions, Value, json, parse_owned_with, to_string_pretty};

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
