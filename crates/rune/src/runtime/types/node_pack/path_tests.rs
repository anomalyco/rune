use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::rc::Rc;

use rune_core::fx::FxHasher;

use super::NodePath;

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[test]
fn node_path_layout_empty_ascii_utf8_and_long_strings() {
    assert_eq!(
        std::mem::size_of::<NodePath>(),
        std::mem::size_of::<usize>()
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<NodePath>(), 8);
        assert_eq!(NodePath::HEADER_BYTES, 16);
    }

    let empty = NodePath::empty();
    assert!(empty.is_empty());
    assert_eq!(empty.as_str(), "");
    assert_eq!(empty.strong_count(), 0);
    assert_eq!(empty.ptr_addr(), None);
    assert_eq!(empty.fx_hash(), 0);
    assert_eq!(NodePath::from(""), empty);
    assert_eq!(NodePath::from(String::new()), empty);
    assert_eq!(NodePath::from(Rc::<str>::from("")), empty);

    let ascii = NodePath::from("/root/list/row-42/title");
    assert_eq!(ascii.as_str(), "/root/list/row-42/title");
    assert_eq!(ascii.strong_count(), 1);
    assert!(ascii.ptr_addr().is_some());
    assert_ne!(ascii.fx_hash(), 0);
    assert_eq!(ascii, "/root/list/row-42/title");
    assert_eq!("/root/list/row-42/title", ascii);
    assert_eq!(ascii, String::from("/root/list/row-42/title"));
    assert_eq!(String::from("/root/list/row-42/title"), ascii);
    assert_eq!(ascii.to_rc().as_ref(), "/root/list/row-42/title");

    let utf8_src = "/根/リスト/🚀-項目/café-naïve";
    let utf8 = NodePath::from(utf8_src);
    assert_eq!(utf8.as_str(), utf8_src);
    assert_eq!(utf8.len(), utf8_src.len());
    assert_eq!(utf8, NodePath::from(utf8_src.to_owned()));
    assert_ne!(utf8, ascii);

    let long_src = "segment/".repeat(512);
    let long = NodePath::from(long_src.as_str());
    assert_eq!(long.as_str(), long_src.as_str());
    assert_eq!(long.len(), long_src.len());
    assert_eq!(String::from(long.clone()), long_src);
}

#[test]
fn node_path_clone_drop_refcounts_and_retire_fast_path() {
    NodePath::clear_retired();

    let p1 = NodePath::from("/panel/item-7");
    let addr = p1.ptr_addr().expect("non-empty path has addr");
    assert_eq!(p1.strong_count(), 1);

    let p2 = p1.clone();
    assert_eq!(p1.strong_count(), 2);
    assert_eq!(p2.strong_count(), 2);
    assert_eq!(p1.ptr_addr(), p2.ptr_addr());

    let p3 = p2.clone();
    assert_eq!(p1.strong_count(), 3);

    // Dropping 3 -> 2 must NOT enqueue a retired path (simulates surviving rebuild).
    drop(p3);
    assert_eq!(p1.strong_count(), 2);
    let batch_none = NodePath::take_retired();
    assert_eq!(batch_none.len(), 0);
    assert!(!batch_none.overflowed);
    NodePath::recycle_retired_batch(batch_none);

    // Dropping 2 -> 1 MUST record the retired path bytes + exact ptr_addr.
    drop(p2);
    assert_eq!(p1.strong_count(), 1);
    let batch = NodePath::take_retired();
    assert_eq!(batch.len(), 1);
    assert!(!batch.overflowed);
    let entries: Vec<(&str, usize)> = batch.iter().collect();
    assert_eq!(entries, vec![("/panel/item-7", addr)]);
    NodePath::recycle_retired_batch(batch);

    // Dropping final owner 1 -> 0 deallocates without re-enqueueing.
    drop(p1);
    let batch_final = NodePath::take_retired();
    assert_eq!(batch_final.len(), 0);
    NodePath::recycle_retired_batch(batch_final);
}

#[test]
fn node_path_borrow_str_hash_equivalence_in_fx_and_std_maps() {
    let samples = ["", "a", "foo", "/root/list/row-12345", "/根/🚀/end"];

    let mut fx_map: FxMap<NodePath, u32> = FxMap::default();
    let mut std_map: HashMap<NodePath, u32> = HashMap::new();

    for (i, &s) in samples.iter().enumerate() {
        let p = NodePath::from(s);
        let mut h_path = FxHasher::default();
        p.hash(&mut h_path);
        let mut h_str = FxHasher::default();
        s.hash(&mut h_str);
        assert_eq!(
            h_path.finish(),
            h_str.finish(),
            "FxHasher mismatch for {s:?}"
        );

        fx_map.insert(p.clone(), i as u32);
        std_map.insert(p, i as u32);
    }

    for (i, &s) in samples.iter().enumerate() {
        assert_eq!(fx_map.get(s), Some(&(i as u32)), "FxHashMap::get({s:?})");
        assert_eq!(std_map.get(s), Some(&(i as u32)), "StdHashMap::get({s:?})");
        let (k, &v) = fx_map.get_key_value(s).expect("key_value present");
        assert_eq!(k.as_str(), s);
        assert_eq!(v, i as u32);
    }
    assert_eq!(fx_map.get("missing"), None);
    assert_eq!(std_map.get("missing"), None);
}
