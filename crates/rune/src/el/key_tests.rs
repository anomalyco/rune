use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[cfg(target_pointer_width = "64")]
use super::TextSpec;
use super::{El, ElKey, TextStr, col, el, row, text};
#[cfg(target_pointer_width = "64")]
use crate::runtime::Node;
use crate::runtime::NodeKey;
use crate::tooling::test_alloc::allocs;
use crate::{Cx, Env, Runtime};

fn hash_val<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn unkeyed_elements_return_none() {
    assert_eq!(el().key_ref(), None);
    assert_eq!(col().key_ref(), None);
    assert_eq!(row().key_ref(), None);
    assert_eq!(text("hello").key_ref(), None);
}

#[test]
fn key_builder_sets_key_ref() {
    let e = el().key("foo");
    assert_eq!(e.key_ref(), Some("foo"));

    let empty = el().key("");
    assert_eq!(empty.key_ref(), Some(""));
}

#[test]
fn key_can_be_overwritten_with_key_and_set_key() {
    let mut e = el().key("first");
    assert_eq!(e.key_ref(), Some("first"));

    e = e.key("second");
    assert_eq!(e.key_ref(), Some("second"));

    e.set_key("third");
    assert_eq!(e.key_ref(), Some("third"));
}

#[test]
fn helper_can_inspect_key_before_mount() {
    fn inspect(el: &El) -> Option<&str> {
        el.key_ref()
    }

    let plain = el();
    assert_eq!(inspect(&plain), None);

    let keyed = el().key(String::from("row-42"));
    assert_eq!(inspect(&keyed), Some("row-42"));
}

#[test]
fn el_key_and_node_key_inline_boundaries_utf8_and_rc_sharing() {
    assert_eq!(std::mem::size_of::<ElKey>(), std::mem::size_of::<Option<String>>());
    assert_eq!(std::mem::size_of::<NodeKey>(), std::mem::size_of::<Option<Rc<str>>>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
        assert_eq!(std::mem::size_of::<TextStr>(), 24);
        assert_eq!(std::mem::size_of::<ElKey>(), 24);
        assert_eq!(std::mem::size_of::<NodeKey>(), 16);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<TextStr>(), 12);
        assert_eq!(std::mem::size_of::<ElKey>(), 12);
        assert_eq!(std::mem::size_of::<NodeKey>(), 8);
    }

    // Absent `NONE` vs empty inline `Some("")`.
    let none_key = NodeKey::NONE;
    assert!(none_key.is_none());
    assert!(!none_key.is_some());
    assert!(!none_key.is_inline());
    assert!(!none_key.is_shared());
    assert_eq!(none_key.as_deref(), None);
    assert_eq!(none_key.shared_heap_info(), None);
    assert_eq!(hash_val(&none_key), hash_val(&Option::<&str>::None));
    assert_eq!(format!("{none_key:?}"), "None");

    // Inline boundary sweep: empty, 1 B, 14 B, 15 B (`NODE_KEY_INLINE_CAP` on 64-bit), 22 B, 23 B,
    // and multi-byte UTF-8.
    const S14: &str = "0123456789abcd";
    const S15: &str = "0123456789abcde";
    const S22: &str = "0123456789012345678901";
    const S23: &str = "01234567890123456789012";
    const UTF8_12: &str = "🦀🦀🦀";
    const UTF8_14: &str = "ééééééé";
    const UTF8_16: &str = "🦀🦀🦀🦀";
    const UTF8_22: &str = "ééééééééééé";
    const UTF8_24: &str = "éééééééééééé";
    assert_eq!(S14.len(), 14);
    assert_eq!(S15.len(), 15);
    assert_eq!(S22.len(), 22);
    assert_eq!(S23.len(), 23);
    assert_eq!(UTF8_12.len(), 12);
    assert_eq!(UTF8_14.len(), 14);
    assert_eq!(UTF8_16.len(), 16);
    assert_eq!(UTF8_22.len(), 22);
    assert_eq!(UTF8_24.len(), 24);

    let cases = [
        "",
        "a",
        "row-49999",
        S14,
        S15,
        S22,
        S23,
        UTF8_12,
        UTF8_14,
        UTF8_16,
        UTF8_22,
        UTF8_24,
    ];
    for &raw in &cases {
        let before = allocs();
        let e = el().key(raw);
        let el_allocs = allocs() - before;
        assert_eq!(e.key_ref(), Some(raw));
        if raw.len() <= ElKey::INLINE_CAP {
            assert_eq!(el_allocs, 0, "El::key({raw:?}) len={} must not allocate", raw.len());
            assert!(e.key.is_inline(), "El::key({raw:?}) must stay inline");
            assert_eq!(e.key.shared_str(), None, "inline ElKey must report shared_str() == None");
        } else {
            assert!(!e.key.is_inline(), "El::key({raw:?}) len={} must spill", raw.len());
            assert_eq!(e.key.shared_str(), Some(raw));
        }

        let before = allocs();
        let nk = NodeKey::from_str(raw);
        let nk_allocs = allocs() - before;
        assert!(nk.is_some());
        assert!(!nk.is_none());
        assert_eq!(nk.as_deref(), Some(raw));
        assert_eq!(nk.clone(), nk);
        assert_eq!(hash_val(&nk), hash_val(&Some(raw)));
        assert_eq!(format!("{nk:?}"), format!("{:?}", Some(raw)));
        assert_ne!(nk, NodeKey::NONE);
        if raw.len() <= NodeKey::INLINE_CAP {
            assert_eq!(nk_allocs, 0, "NodeKey::from_str({raw:?}) must not allocate");
            assert!(nk.is_inline());
            assert!(!nk.is_shared());
            assert_eq!(nk.shared_heap_info(), None);
        } else {
            assert!(!nk.is_inline());
            assert!(nk.is_shared());
            assert_eq!(nk.shared_heap_info(), Some((1, raw)));
        }

        // Cross-representation equality: inline `NodeKey` equals `Shared(Rc<str>)` with same text.
        let rc_nk = NodeKey::from_rc(Rc::from(raw));
        assert_eq!(nk, rc_nk);
        assert_eq!(hash_val(&nk), hash_val(&rc_nk));
    }

    // Long and short `Rc<str>` keys preserve pointer identity with zero heap allocations.
    for raw in ["short-rc", "long-shared-rc-key-exceeding-twenty-two-bytes-easily"] {
        let shared: Rc<str> = Rc::from(raw);
        let before = allocs();
        let e = el().key(Rc::clone(&shared));
        let nk = e.key.to_node_key();
        let nk_clone = nk.clone();
        assert_eq!(allocs() - before, 0, "Rc<str> ElKey/NodeKey must allocate 0 bytes");
        assert_eq!(e.key.shared_str(), Some(raw));
        assert!(Rc::ptr_eq(&e.key.shared_rc().unwrap(), &shared));
        assert!(Rc::ptr_eq(&nk.shared_rc().unwrap(), &shared));
        assert!(Rc::ptr_eq(&nk_clone.shared_rc().unwrap(), &shared));
        assert_eq!(nk.as_deref(), Some(raw));
        assert_eq!(nk.shared_heap_info().unwrap().1, raw);
    }

    // End-to-end Runtime flatten keeps short keys inline on `Node::key`.
    fn flatten_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .child(el().key("row-49999").size(100.0, 20.0))
            .child(el().key(UTF8_14).size(100.0, 20.0))
            .child(el().key(S15).size(100.0, 20.0))
            .child(el().key(S23).size(100.0, 20.0))
    }

    let mut rt = Runtime::new((), flatten_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for key in ["row-49999", UTF8_14, S15, S23] {
        let node = rt
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .expect("flattened keyed node");
        assert_eq!(node.key.is_inline(), key.len() <= NodeKey::INLINE_CAP);
        assert_eq!(node.key.is_shared(), key.len() > NodeKey::INLINE_CAP);
    }
}

#[test]
fn el_key_as_bytes_matches_as_deref_across_variants() {
    assert_eq!(ElKey::NONE.as_bytes(), None);
    let cases = [
        "",
        "a",
        "row-42",
        "é🦀",
        "0123456789abcde",
        "0123456789012345678901",
        "01234567890123456789012",
        "ééééééé",
    ];
    for raw in cases {
        let e = el().key(raw);
        assert_eq!(e.key.as_bytes(), Some(raw.as_bytes()));
        assert_eq!(e.key.as_bytes(), e.key.as_deref().map(str::as_bytes));
    }
    for raw in ["short-rc", "é🦀", "long-shared-rc-key-exceeding-twenty-two-bytes"] {
        let e = el().key(Rc::<str>::from(raw));
        assert_eq!(e.key.as_bytes(), Some(raw.as_bytes()));
    }
}

#[test]
fn el_key_set_from_row_key_matches_el_key() {
    use super::virtual_list::RowKey;

    let s15 = "a".repeat(15);
    let s16 = "b".repeat(16);
    let s22 = "c".repeat(22);
    let s23 = "d".repeat(23);
    let s40 = "e".repeat(40);
    let cases = [
        "",
        "a",
        "row-42",
        "0123456789",
        "0123456789a",
        s15.as_str(),
        s16.as_str(),
        s22.as_str(),
        s23.as_str(),
        s40.as_str(),
        "é🦀",
        "ééééééé",
        "🦀🦀🦀🦀",
        "ééééééééééé",
        "éééééééééééé",
        "café-spilled-row-key-with-π-and-🦀",
    ];
    for raw in cases {
        let rk = RowKey::new(raw);
        let expected = el().key(rk.as_str());
        let mut actual = ElKey::NONE;
        actual.set_from_row_key(&rk);
        assert_eq!(actual.as_deref(), expected.key.as_deref(), "as_deref mismatch for {raw:?}");
        assert_eq!(actual.as_bytes(), expected.key.as_bytes(), "as_bytes mismatch for {raw:?}");
        assert_eq!(actual.is_inline(), expected.key.is_inline(), "is_inline mismatch for {raw:?}");
        assert_eq!(actual.shared_str(), expected.key.shared_str(), "shared_str mismatch for {raw:?}");
    }

    let mut slot = ElKey::NONE;
    let spilled = RowKey::new(&s40);
    let short = RowKey::new("cell-7");
    slot.set_from_row_key(&spilled);
    assert_eq!(slot.as_deref(), Some(s40.as_str()));
    assert!(!slot.is_inline());
    slot.set_from_row_key(&short);
    assert_eq!(slot.as_deref(), Some("cell-7"));
    assert_eq!(slot.is_inline(), "cell-7".len() <= ElKey::INLINE_CAP);
}
