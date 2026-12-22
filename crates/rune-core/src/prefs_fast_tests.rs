use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::BuildHasherDefault;

use rune_json::{JsonSink, JsonWriter};

use super::tests::MemStore;
use super::*;

type DeterministicMap<V> = HashMap<String, V, BuildHasherDefault<DefaultHasher>>;

fn reference_btree(text: &str) -> BTreeMap<String, Value> {
    let root = rune_json::parse_owned(text).unwrap();
    let mut map = BTreeMap::new();
    for (k, v) in root.as_object().unwrap() {
        map.insert(k.clone(), v.clone());
    }
    map
}

fn encode_btree<S: JsonSink>(mut writer: JsonWriter<'_, S>, map: &BTreeMap<String, Value>) {
    writer.begin_object().unwrap();
    for (k, v) in map {
        writer.key(k).unwrap();
        writer.value(v).unwrap();
    }
    writer.end_object().unwrap();
    writer.finish().unwrap();
}

#[test]
fn from_entries_adopts_strictly_sorted_vec_without_reallocation() {
    let empty: Vec<(String, Value)> = Vec::new();
    let empty_ptr = empty.as_ptr();
    let adopted_empty = PrefsEntries::from_entries(empty);
    assert!(adopted_empty.is_empty());
    assert_eq!(adopted_empty.as_slice().len(), 0usize);
    assert_eq!(adopted_empty.as_slice().as_ptr(), empty_ptr);

    let single = vec![(String::from("only"), Value::Bool(true))];
    let single_ptr = single.as_ptr();
    let adopted_single = PrefsEntries::from_entries(single);
    assert_eq!(adopted_single.as_slice().as_ptr(), single_ptr);
    assert_eq!(adopted_single.get("only"), Some(&Value::Bool(true)));

    let sorted = vec![
        (String::from("alpha"), Value::Int(1i64)),
        (String::from("beta"), Value::Int(2i64)),
        (String::from("gamma"), Value::Int(3i64)),
        (String::from("zeta"), Value::Int(4i64)),
    ];
    let sorted_ptr = sorted.as_ptr();
    let key_ptr = sorted[1].0.as_ptr();
    let adopted = PrefsEntries::from_entries(sorted);
    assert_eq!(adopted.as_slice().as_ptr(), sorted_ptr);
    assert_eq!(adopted.as_slice()[1].0.as_ptr(), key_ptr);
    assert_eq!(adopted.as_slice().len(), 4usize);
}

#[test]
fn parse_map_str_preserves_last_duplicate_key_and_rejects_non_objects() {
    let cases = [
        r#"{}"#,
        r#"{"a":1}"#,
        r#"{"z":1,"m":2,"a":3}"#,
        r#"{"a":1,"a":2}"#,
        r#"{"x":1,"a":"first","x":3,"a":false,"a":99}"#,
        r#"{"k":1,"k":2,"k":3,"k":4}"#,
        r#"{"":0,"\u00e9":1,"":2,"b":3,"a":4,"\u00e9":5}"#,
        r#"{"dup":"bad","unique":true,"dup":[1,2],"other":null,"dup":{"nested":7}}"#,
    ];
    for case in cases {
        let parsed = value::parse_map_str(case).unwrap();
        let expected = reference_btree(case);
        assert!(parsed.as_slice().windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(parsed.as_slice().len(), expected.len());
        for ((k, v), (ek, ev)) in parsed.as_slice().iter().zip(expected.iter()) {
            assert_eq!(k, ek);
            assert_eq!(v, ev);
        }
    }

    let dup_sorted = value::parse_map_str(r#"{"a":99,"x":3}"#).unwrap();
    let dup_unsorted =
        value::parse_map_str(r#"{"x":1,"a":"first","x":3,"a":false,"a":99}"#).unwrap();
    assert_eq!(dup_sorted, dup_unsorted);
    assert_eq!(dup_sorted.clone(), dup_unsorted);
    assert!(!format!("{dup_sorted:?}").is_empty());

    let empty = PrefsEntries::default();
    assert_eq!(empty, PrefsEntries::new());
    assert!(empty.is_empty());

    for invalid in ["", "{bad", "[]", "[1,2]", "42", r#""text""#, "true", "null"] {
        assert!(value::parse_map_str(invalid).is_none());
    }
}

#[test]
fn parse_map_str_and_maps_handle_large_shuffled_duplicates() {
    let mut pairs = Vec::with_capacity(36usize);
    let mut expected_btree = BTreeMap::new();
    let mut expected_hash = DeterministicMap::default();
    for step in 0u32..36u32 {
        let key_idx = (step * 7u32 + 3u32) % 12u32;
        let key = format!("key_{key_idx:02}");
        if step < 24u32 && step % 3u32 == 0u32 {
            pairs.push((key.clone(), Value::String(String::from("superseded"))));
            expected_btree.remove(&key);
            expected_hash.remove(&key);
        } else {
            let val = step + 100u32;
            pairs.push((key.clone(), Value::Int(i64::from(val))));
            expected_btree.insert(key.clone(), val);
            expected_hash.insert(key, val);
        }
    }
    assert_eq!(expected_btree.len(), 12usize);
    let obj = Value::Object(pairs.clone());
    let decoded_btree = BTreeMap::<String, u32>::from_prefs_value(&obj).unwrap();
    let decoded_hash = HashMap::<String, u32>::from_prefs_value(&obj).unwrap();
    let decoded_custom = DeterministicMap::<u32>::from_prefs_value(&obj).unwrap();
    assert_eq!(decoded_btree, expected_btree);
    assert_eq!(decoded_hash.len(), expected_btree.len());
    for (k, v) in &expected_btree {
        assert_eq!(decoded_hash.get(k), Some(v));
    }
    assert_eq!(decoded_custom, expected_hash);

    let entries = PrefsEntries::from_entries(pairs);
    assert!(entries.as_slice().windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(entries.as_slice().len(), expected_btree.len());
    for (k, v) in &expected_btree {
        assert_eq!(entries.get(k), Some(&Value::Int(i64::from(*v))));
    }
}

#[test]
fn from_prefs_value_maps_cover_sorted_fast_path_and_errors() {
    let sorted = rune_json::parse_owned(r#"{"a":1,"b":2,"c":3}"#).unwrap();
    let btree = BTreeMap::<String, u32>::from_prefs_value(&sorted).unwrap();
    let hash = DeterministicMap::<u32>::from_prefs_value(&sorted).unwrap();
    assert_eq!(btree.get("a"), Some(&1u32));
    assert_eq!(btree.get("b"), Some(&2u32));
    assert_eq!(btree.get("c"), Some(&3u32));
    assert_eq!(hash.get("a"), Some(&1u32));
    assert_eq!(hash.get("c"), Some(&3u32));

    let dup_ok = rune_json::parse_owned(r#"{"b":"bad","a":null,"b":[1],"b":7,"a":4}"#).unwrap();
    let btree_dup = BTreeMap::<String, u32>::from_prefs_value(&dup_ok).unwrap();
    let hash_dup = DeterministicMap::<u32>::from_prefs_value(&dup_ok).unwrap();
    assert_eq!(btree_dup.get("a"), Some(&4u32));
    assert_eq!(btree_dup.get("b"), Some(&7u32));
    assert_eq!(hash_dup.get("a"), Some(&4u32));
    assert_eq!(hash_dup.get("b"), Some(&7u32));

    let bad_sorted = rune_json::parse_owned(r#"{"a":1,"b":"nope"}"#).unwrap();
    assert!(BTreeMap::<String, u32>::from_prefs_value(&bad_sorted).is_none());
    assert!(DeterministicMap::<u32>::from_prefs_value(&bad_sorted).is_none());

    let bad_last = rune_json::parse_owned(r#"{"b":1,"a":2,"b":"nope"}"#).unwrap();
    assert!(BTreeMap::<String, u32>::from_prefs_value(&bad_last).is_none());
    assert!(DeterministicMap::<u32>::from_prefs_value(&bad_last).is_none());

    let empty = rune_json::parse_owned("{}").unwrap();
    assert!(BTreeMap::<String, u32>::from_prefs_value(&empty).unwrap().is_empty());
    assert!(DeterministicMap::<u32>::from_prefs_value(&empty).unwrap().is_empty());

    let non_object = Value::Array(vec![Value::Int(1i64)]);
    assert!(BTreeMap::<String, u32>::from_prefs_value(&non_object).is_none());
    assert!(HashMap::<String, u32>::from_prefs_value(&non_object).is_none());
}

#[test]
fn insert_reuses_key_allocation_and_remove_clear_maintain_order() {
    let mut entries = PrefsEntries::new();
    entries.insert("middle_key_name", Value::Int(10i64));
    entries.insert("alpha_key_name", Value::Int(1i64));
    entries.insert("omega_key_name", Value::Int(20i64));
    entries.insert("beta_key_name", Value::Int(2i64));
    assert!(entries.as_slice().windows(2).all(|w| w[0].0 < w[1].0));

    let mid_ptr = entries.as_slice()[2].0.as_ptr();
    let mid_cap = entries.as_slice()[2].0.capacity();
    entries.insert("middle_key_name", Value::String(String::from("updated")));
    assert_eq!(entries.as_slice()[2].0.as_ptr(), mid_ptr);
    assert_eq!(entries.as_slice()[2].0.capacity(), mid_cap);
    assert_eq!(
        entries.get("middle_key_name"),
        Some(&Value::String(String::from("updated"))),
    );
    assert_eq!(entries.as_slice().len(), 4usize);

    assert_eq!(entries.remove("missing"), None);
    assert_eq!(entries.remove("beta_key_name"), Some(Value::Int(2i64)));
    assert!(!entries.contains_key("beta_key_name"));
    assert!(entries.contains_key("middle_key_name"));
    assert!(entries.as_slice().windows(2).all(|w| w[0].0 < w[1].0));
    assert_eq!(entries.as_slice().len(), 3usize);

    entries.clear();
    assert!(entries.is_empty());
    assert_eq!(entries.get("alpha_key_name"), None);
    assert!(!entries.contains_key("omega_key_name"));
}

#[test]
fn store_set_remove_clear_and_reload_equality_parity() {
    let store = MemStore::default();
    let storage_key = store::key("fast-parity");
    store.put(&storage_key, r#"{"z":1,"a":"old","m":2,"a":10}"#);

    let mut prefs = store.open("fast-parity");
    assert_eq!(prefs.get::<i64>("a"), Some(10i64));
    assert_eq!(prefs.get::<i64>("m"), Some(2i64));
    assert_eq!(prefs.get::<i64>("z"), Some(1i64));
    assert!(!prefs.reload());

    store.put(&storage_key, r#"{"a":10,"m":2,"z":1}"#);
    assert!(!prefs.reload());

    store.put(&storage_key, r#"{"m":0,"m":2,"z":1,"a":10}"#);
    assert!(!prefs.reload());

    store.put(&storage_key, r#"{"a":10,"m":3,"z":1}"#);
    assert!(prefs.reload());
    assert_eq!(prefs.get::<i64>("m"), Some(3i64));

    store.put(&storage_key, r#"{"a":10,"m":3,"sibling":true,"z":1}"#);
    prefs.set("a", &11i64).unwrap();
    assert_eq!(prefs.get::<i64>("a"), Some(11i64));
    assert_eq!(prefs.get::<bool>("sibling"), Some(true));
    assert_eq!(
        store.get(&storage_key).unwrap().as_deref(),
        Some(r#"{"a":11,"m":3,"sibling":true,"z":1}"#),
    );

    prefs.remove("absent").unwrap();
    prefs.remove("m").unwrap();
    assert!(!prefs.contains("m"));
    assert_eq!(
        store.get(&storage_key).unwrap().as_deref(),
        Some(r#"{"a":11,"sibling":true,"z":1}"#),
    );

    prefs.clear().unwrap();
    assert!(!prefs.contains("a"));
    assert_eq!(store.get(&storage_key).unwrap().as_deref(), Some("{}"));
}

#[test]
fn write_map_compact_matches_btree_reference_byte_for_byte() {
    let cases = [
        "{}",
        r#"{"a":1}"#,
        r#"{"b":"x","a":1}"#,
        r#"{"z":[1,true,null],"a":"quote\"slash\\","":0,"a":"final","nested":{"k":2,"j":1}}"#,
    ];
    for case in cases {
        let parsed = value::parse_map_str(case).unwrap();
        let actual = value::write_map_compact(&parsed).unwrap();
        let expected_map = reference_btree(case);
        let mut expected = String::new();
        encode_btree(JsonWriter::compact(&mut expected), &expected_map);
        assert_eq!(actual, expected);
    }

    let simple = value::parse_map_str(r#"{"b":"x","a":1}"#).unwrap();
    assert_eq!(value::write_map_compact(&simple).unwrap(), r#"{"a":1,"b":"x"}"#);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn write_map_pretty_and_parse_map_bytes_match_btree_reference() {
    let cases = [
        "{}",
        r#"{"z":2,"a":1,"m":[true,false,null],"a":9}"#,
    ];
    for case in cases {
        let parsed = value::parse_map_str(case).unwrap();
        let actual = value::write_map_pretty(&parsed).unwrap();
        let expected_map = reference_btree(case);
        let mut expected = Vec::new();
        encode_btree(JsonWriter::pretty(&mut expected), &expected_map);
        assert_eq!(actual, expected);
        assert_eq!(value::parse_map_bytes(&actual), Some(parsed));
    }

    assert!(value::parse_map_bytes(&[0xffu8, 0xfeu8]).is_none());
    assert!(value::parse_map_bytes(b"[1,2]").is_none());
}
