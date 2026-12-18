use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Object, ObjectIndex, Value, json, parse, parse_owned};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn into_string_and_into_object() {
    assert_send_sync::<Object>();
    assert_send_sync::<ObjectIndex<'_>>();

    assert_eq!(Value::from("").into_string(), Some(String::new()));
    assert_eq!(
        Value::from("hello").into_string(),
        Some(String::from("hello"))
    );
    for non_str in [
        Value::Null,
        Value::Bool(true),
        Value::Int(1),
        Value::Uint(1),
        Value::Float(1.0),
        json!(["a"]),
        json!({ "a": 1 }),
    ] {
        assert_eq!(non_str.into_string(), None);
    }

    assert_eq!(json!({}).into_object(), Some(Vec::new()));
    assert_eq!(
        json!({ "a": 1, "b": "two" }).into_object(),
        Some(vec![
            (String::from("a"), Value::Int(1)),
            (String::from("b"), Value::from("two")),
        ])
    );
    for non_obj in [
        Value::Null,
        Value::Bool(false),
        Value::Int(1),
        Value::Uint(1),
        Value::Float(1.0),
        Value::from("a"),
        json!([1]),
    ] {
        assert_eq!(non_obj.into_object(), None);
    }
}

#[test]
fn int_and_uint_partial_eq() {
    assert_eq!(Value::Int(42), Value::Uint(42));
    assert_eq!(Value::Uint(42), Value::Int(42));
    assert_eq!(Value::Int(0), Value::Uint(0));
    assert_ne!(Value::Int(0), Value::Uint(1));
    assert_ne!(Value::Uint(1), Value::Int(0));
    assert_ne!(Value::Int(-1), Value::Uint(u64::MAX));
    assert_ne!(Value::Uint(u64::MAX), Value::Int(-1));
    assert_ne!(Value::Int(-1), Value::Uint(0));
    assert_ne!(Value::Int(i64::MIN), Value::Uint(1_u64 << 63));
    assert_eq!(Value::Int(i64::MAX), Value::Uint(i64::MAX as u64));
    assert_eq!(Value::Uint(i64::MAX as u64), Value::Int(i64::MAX));
    assert_ne!(Value::Int(i64::MAX), Value::Uint(i64::MAX as u64 + 1));

    // Float remains distinct from Int/Uint to preserve PartialEq transitivity.
    assert_ne!(Value::Int(1), Value::Float(1.0));
    assert_ne!(Value::Uint(1), Value::Float(1.0));

    // Works inside nested containers iteratively.
    let a = json!({ "n": [Value::Int(42), Value::Uint(i64::MAX as u64)] });
    let b = json!({ "n": [Value::Uint(42), Value::Int(i64::MAX)] });
    assert_eq!(a, b);
}

#[test]
fn rfc6901_pointer_and_pointer_mut() {
    let raw = r#"{
        "foo": ["bar", "baz"],
        "": 0,
        "a/b": 1,
        "c%d": 2,
        "e^f": 3,
        "g|h": 4,
        "i\\j": 5,
        "k\"l": 6,
        " ": 7,
        "m~n": 8,
        "~1": 9,
        "/0": 10,
        "café/☕": 11
    }"#;
    let mut val = parse_owned(raw).unwrap();
    let doc = parse(raw).unwrap();

    let cases: [(&str, Value); 14] = [
        ("", val.clone()),
        ("/foo", json!(["bar", "baz"])),
        ("/foo/0", Value::from("bar")),
        ("/foo/1", Value::from("baz")),
        ("/", Value::Int(0)),
        ("/a~1b", Value::Int(1)),
        ("/c%d", Value::Int(2)),
        ("/e^f", Value::Int(3)),
        ("/g|h", Value::Int(4)),
        ("/i\\j", Value::Int(5)),
        ("/k\"l", Value::Int(6)),
        ("/ ", Value::Int(7)),
        ("/m~0n", Value::Int(8)),
        ("/~01", Value::Int(9)),
    ];
    for (ptr, expected) in &cases {
        assert_eq!(val.pointer(ptr), Some(expected), "Value::pointer({ptr:?})");
        assert_eq!(
            doc.pointer(ptr).map(crate::Node::to_value),
            Some(expected.clone()),
            "Document::pointer({ptr:?})"
        );
    }
    assert_eq!(val.pointer("/~10"), Some(&Value::Int(10)));
    assert_eq!(val.pointer("/café~1☕"), Some(&Value::Int(11)));

    // Nested empty keys.
    let nested_empty = json!({ "": { "": "ok" } });
    assert_eq!(nested_empty.pointer("//"), Some(&Value::from("ok")));

    // Invalid pointers, malformed escapes, leading zeros, '-', out-of-bounds, overflow.
    for bad in [
        "foo",
        "0",
        "~",
        "/missing",
        "/~",
        "/~2",
        "/a~",
        "/foo/",
        "/foo/2",
        "/foo/-",
        "/foo/00",
        "/foo/01",
        "/foo/+0",
        "/foo/-1",
        "/foo/999999999999999999999999999999",
        "/foo/0/nested",
        "/a~1b/0",
    ] {
        assert_eq!(val.pointer(bad), None, "expected None for {bad:?}");
        assert_eq!(val.pointer_mut(bad), None, "expected None mut for {bad:?}");
        assert!(doc.pointer(bad).is_none(), "expected Node None for {bad:?}");
    }

    // pointer_mut updates in place.
    *val.pointer_mut("/foo/1").unwrap() = Value::from("updated");
    *val.pointer_mut("/a~1b").unwrap() = Value::Int(99);
    assert_eq!(val.pointer("/foo/1"), Some(&Value::from("updated")));
    assert_eq!(val.pointer("/a~1b"), Some(&Value::Int(99)));
}

#[test]
fn object_indexing_10k_order_duplicates_and_tree_fallback() {
    // Small inline mode (<= 32) transitioning cleanly to indexed mode (> 32).
    let mut obj = Object::new();
    assert!(obj.is_empty());
    assert_eq!(obj["missing"], Value::Null);

    for i in 0..10_000_i64 {
        let key = format!("key_{i:05}");
        assert_eq!(obj.insert(key, i), None);
    }
    assert_eq!(obj.len(), 10_000);
    for i in 0..10_000_i64 {
        let key = format!("key_{i:05}");
        assert!(obj.contains_key(&key));
        assert_eq!(obj.get(&key), Some(&Value::Int(i)));
        assert_eq!(obj.as_slice()[i as usize].0, key);
    }

    // Overwrite preserves insertion order and returns previous value.
    assert_eq!(obj.insert("key_00042", 999_999), Some(Value::Int(42)));
    assert_eq!(obj.as_slice()[42].0, "key_00042");
    assert_eq!(obj["key_00042"], Value::Int(999_999));
    obj["key_05000"] = Value::Int(-5);
    assert_eq!(obj.get("key_05000"), Some(&Value::Int(-5)));
    assert_eq!(obj.len(), 10_000);

    // Clone and PartialEq (positional).
    let cloned = obj.clone();
    assert_eq!(obj, cloned);
    assert_eq!(cloned.get("key_09999"), Some(&Value::Int(9_999)));

    // Tree fallback parity.
    obj.force_tree_for_test();
    assert_eq!(obj.get("key_00042"), Some(&Value::Int(999_999)));
    assert_eq!(obj.insert("key_10000", 10_000), None);
    assert_eq!(obj.get("key_10000"), Some(&Value::Int(10_000)));
    assert_eq!(obj.remove("missing"), None);
    assert_eq!(obj.remove("key_10000"), Some(Value::Int(10_000)));

    // Borrowed ObjectIndex lookup.
    let val = obj.into_value();
    let idx = val.object_index().unwrap();
    assert_eq!(idx.len(), 10_000);
    assert_eq!(idx.get("key_00042"), Some(&Value::Int(999_999)));
    assert_eq!(idx.get("absent"), None);

    // Value::extend_object merges in O(N + M) amortized and rejects scalars.
    let mut target = Value::Null;
    assert!(target.extend_object((0..500_i64).map(|i| (format!("k{i}"), Value::Int(i)))));
    assert!(target.extend_object(vec![
        (String::from("k10"), Value::Int(-10)),
        (String::from("k500"), Value::Int(500)),
    ]));
    assert_eq!(target.len(), 501);
    assert_eq!(target.get("k10"), Some(&Value::Int(-10)));
    assert_eq!(target.get("k500"), Some(&Value::Int(500)));
    assert!(target.extend_object(core::iter::empty()));
    let mut scalar = Value::Int(7);
    assert!(!scalar.extend_object(vec![(String::from("a"), Value::Int(1))]));
    assert_eq!(scalar, Value::Int(7));

    // Duplicates: last-wins lookup, remove drops all, dedup preserves first-seen order.
    let mut dup = Object::from_entries(vec![
        (String::from("a"), Value::Int(1)),
        (String::from("b"), Value::Int(2)),
        (String::from("a"), Value::Int(3)),
    ]);
    assert_eq!(dup.get("a"), Some(&Value::Int(3)));
    let mut dup_rm = dup.clone();
    assert_eq!(dup_rm.remove("a"), Some(Value::Int(3)));
    assert_eq!(dup_rm.as_slice(), &[(String::from("b"), Value::Int(2))]);
    dup.dedup();
    assert_eq!(
        dup.as_slice(),
        &[
            (String::from("a"), Value::Int(3)),
            (String::from("b"), Value::Int(2)),
        ]
    );
}
