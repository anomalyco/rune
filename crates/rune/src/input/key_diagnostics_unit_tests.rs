use super::*;
use crate::{col, el};

#[test]
fn duplicate_keys_report_both_sources_and_allow_other_parents() {
    let first = el().key("card");
    let second = el().key("card");
    let first_source = first.key_location();
    let second_source = second.key_location();
    let tree = col().key("cards").children([first, second]);
    let found = warnings(&tree);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("\"card\""));
    assert!(found[0].contains(&first_source));
    assert!(found[0].contains(&second_source));
    #[cfg(debug_assertions)]
    assert_ne!(first_source, second_source);
    assert!(
        warnings(&col().children([
            col().key("a").child(el().key("card")),
            col().key("b").child(el().key("card")),
            el(),
            el(),
        ]))
        .is_empty()
    );
}

/// A memo's children are checked once, when it builds: a clean memo is skipped and left
/// shared, and repair copies out only the memo holding the duplicate.
#[test]
fn memos_are_checked_when_built_and_only_a_dirty_one_is_expanded() {
    fn memo(key: &str, children: Vec<El>) -> El {
        let mut root = el().key(key);
        let duplicate_keys = memo_children_have_duplicates(&root, &children);
        let children = std::rc::Rc::new(crate::memo::Shared {
            children: children.into_boxed_slice(),
            focused_input: false,
            duplicate_keys,
            has_virtual: false,
            has_portal: false,
            has_overlay_target: false,
            reusable: false,
            has_path_bind: false,
            has_pixels: false,
            has_surface: false,
            has_retained: false,
            has_extra_tail: false,
            has_input_or_ime: false,
        });
        root.cold.set_memo(crate::memo::BuiltRc::new(crate::memo::Built {
            id: 0,
            identity: None,
            reusable: false,
            has_path_bind: false,
            has_pixels: false,
            has_surface: false,
            has_portal: false,
            has_overlay_target: false,
            has_retained: false,
            retained_siblings: None,
            region: false,
            own_bytes: 0,
            closure_extra_bytes: 0,
            max_subtree_bytes: 0,
            root: el(),
            children,
        }));
        root
    }
    let clean_memo = || memo("a", vec![el().key("x"), el().key("y").child(el().key("z"))]);
    let tree = col().children([clean_memo(), memo("b", vec![el().key("x")])]);
    assert!(clean(&tree));
    let dirty = memo(
        "c",
        vec![el().key("p").children([el().key("x"), el().key("x")])],
    );
    assert!(dirty.memo_children().unwrap().duplicate_keys);
    let mut tree = col().children([clean_memo(), dirty]);
    assert!(!clean(&tree));
    let found = repair(&mut tree);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].parent_path, "#0/c/p");
    assert_eq!(found[0].sibling_count, 2);
    assert!(
        found[0].message.contains("under \"#0/c/p\""),
        "{}",
        found[0].message
    );
    assert!(
        tree.children[0].memo_children().is_some(),
        "the clean memo stays shared"
    );
    assert!(tree.children[1].memo_children().is_none());
    let keys: Vec<_> = tree.children[1].children[0]
        .children
        .iter()
        .map(|c| c.key.to_string_opt().unwrap())
        .collect();
    assert_eq!(keys, ["x", "x#dup1"]);
    assert!(clean(&tree));
    // Sibling keys past the short-list compare go through the hashes.
    let wide = |dup: bool| {
        col().children((0..40).map(|i| {
            el().key(if dup && i == 39 {
                "k3".to_string()
            } else {
                format!("k{i}")
            })
        }))
    };
    assert!(clean(&wide(false)));
    assert!(!clean(&wide(true)));
}

/// The per-commit repair of a 3,700-row tree without duplicates allocates nothing.
#[test]
fn repairing_a_tree_without_duplicates_allocates_nothing() {
    let row = |i: usize| {
        el().key(format!("row:{i}"))
            .children([el().key("title"), el().key("meta").child(el().key("time"))])
    };
    let mut tree = col().key("root").children([
        col().key("rows").children((0..3700).map(row)),
        el().key("footer"),
    ]);
    assert!(repair(&mut tree).is_empty());
    let before = crate::tooling::test_alloc::allocs();
    let t = crate::time::now();
    assert!(repair(&mut tree).is_empty());
    let elapsed = t.elapsed();
    assert_eq!(crate::tooling::test_alloc::allocs() - before, 0);
    eprintln!("clean 3,700-row repair: {elapsed:?}");
}

#[test]
fn repair_keeps_the_first_and_renames_later_duplicates_deterministically() {
    let keys = |el: &El| {
        el.children
            .iter()
            .map(|c| c.key.to_string_opt().unwrap_or_default())
            .collect::<Vec<_>>()
    };
    let build = || {
        col().children([
            el().key("row:R-94"),
            el().key("row:R-94#dup1"),
            el(),
            el().key("row:R-94"),
            el().key("row:R-94"),
            col().key("inner").children([el().key("x"), el().key("x")]),
        ])
    };
    let mut tree = build();
    let found = repair(&mut tree);
    assert_eq!(
        found.iter().map(|d| d.key.as_str()).collect::<Vec<_>>(),
        ["row:R-94", "row:R-94", "x"]
    );
    assert_eq!(found[0].parent_path, "#0");
    assert_eq!(found[0].sibling_count, 6);
    assert_eq!(found[2].parent_path, "#0/inner");
    assert_eq!(found[2].sibling_count, 2);
    assert_eq!(
        keys(&tree),
        [
            "row:R-94",
            "row:R-94#dup1",
            "",
            "row:R-94#dup2",
            "row:R-94#dup3",
            "inner"
        ]
    );
    assert_eq!(keys(&tree.children[5]), ["x", "x#dup1"]);
    assert!(warnings(&tree).is_empty());
    let mut again = build();
    repair(&mut again);
    assert_eq!(
        keys(&again),
        keys(&tree),
        "the same tree repairs the same way every build"
    );
    let mut clean = col().children([el().key("a"), el().key("b")]);
    assert!(repair(&mut clean).is_empty());
}
