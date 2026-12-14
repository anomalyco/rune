use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::{El, ElKey, TextSpec, TextStr, col, el, row, text};
use crate::runtime::{Node, NodeKey};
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
        assert_eq!(std::mem::size_of::<Node>(), 144);
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
        assert_eq!(std::mem::size_of::<TextStr>(), 24);
        assert_eq!(std::mem::size_of::<ElKey>(), 24);
        assert_eq!(std::mem::size_of::<NodeKey>(), 16);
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

    // Inline boundary sweep: empty, 1 B, 14 B, NODE_KEY_INLINE_CAP, 22 B, 23 B, and multi-byte UTF-8.
    let s14 = "0123456789abcd";
    let s22 = "0123456789012345678901";
    let s23 = "01234567890123456789012";
    let utf8_12 = "🦀🦀🦀";
    let utf8_14 = "ééééééé";
    let utf8_16 = "🦀🦀🦀🦀";
    let utf8_22 = "ééééééééééé";
    let utf8_24 = "éééééééééééé";
    assert_eq!(s14.len(), 14);
    assert_eq!(s22.len(), 22);
    assert_eq!(s23.len(), 23);
    assert_eq!(utf8_12.len(), 12);
    assert_eq!(utf8_14.len(), 14);
    assert_eq!(utf8_16.len(), 16);
    assert_eq!(utf8_22.len(), 22);
    assert_eq!(utf8_24.len(), 24);

    let cases = [
        "",
        "a",
        "row-49999",
        s14,
        s22,
        s23,
        utf8_12,
        utf8_14,
        utf8_16,
        utf8_22,
        utf8_24,
    ];
    for &raw in &cases {
        let before = allocs();
        let e = el().key(raw);
        let el_allocs = allocs() - before;
        assert_eq!(e.key_ref(), Some(raw));
        if raw.len() <= ElKey::INLINE_CAP {
            assert_eq!(el_allocs, 0, "El::key({raw:?}) len={} must not allocate", raw.len());
            assert!(e.key.is_inline(), "El::key({raw:?}) must stay inline");
        } else {
            assert!(!e.key.is_inline(), "El::key({raw:?}) len={} must spill", raw.len());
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
        assert!(Rc::ptr_eq(&e.key.shared_rc().unwrap(), &shared));
        assert!(Rc::ptr_eq(&nk.shared_rc().unwrap(), &shared));
        assert!(Rc::ptr_eq(&nk_clone.shared_rc().unwrap(), &shared));
        assert_eq!(nk.as_deref(), Some(raw));
        assert_eq!(nk.shared_heap_info().unwrap().1, raw);
    }

    // End-to-end Runtime flatten keeps short keys inline on `Node::key`.
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col()
                .key("root")
                .size(200.0, 200.0)
                .child(el().key("row-49999").size(100.0, 20.0))
                .child(el().key(utf8_14).size(100.0, 20.0))
                .child(el().key(s23).size(100.0, 20.0))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let row_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("row-49999")).unwrap();
    let utf8_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(utf8_14)).unwrap();
    let long_node = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(s23)).unwrap();
    #[cfg(target_pointer_width = "64")]
    {
        assert!(row_node.key.is_inline());
        assert!(utf8_node.key.is_inline());
    }
    assert!(long_node.key.is_shared());
}