use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::erased::{ErasedMenuItem, MenuActionHandler};
use super::items::{Description, EntryKind, ItemKind, MenuItem};
use crate::Tx;

fn walk_desc_titles(root: &Description) -> Vec<(&str, &'static str)> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(desc) = stack.pop() {
        let tag = match &desc.kind {
            EntryKind::Action => "action",
            EntryKind::Separator => "sep",
            EntryKind::Submenu(children) => {
                stack.extend(children.iter().rev());
                "sub"
            }
        };
        out.push((desc.meta.title.as_str(), tag));
    }
    out
}

fn walk_item_titles<S>(root: &MenuItem<S>) -> Vec<(&str, &'static str)> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(item) = stack.pop() {
        let tag = match &item.kind {
            ItemKind::Action(_) => "action",
            ItemKind::Separator => "sep",
            ItemKind::Submenu(children) => {
                stack.extend(children.iter().rev());
                "sub"
            }
        };
        out.push((item.title(), tag));
    }
    out
}

#[test]
fn iterative_clone_split_and_into_typed_preserve_branching_order() {
    let log = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let make_action = |label: &'static str| {
        let log = Arc::clone(&log);
        MenuActionHandler::new(move |_: &mut (), _: &mut Tx| {
            log.lock().unwrap().push(label);
        })
    };

    let h1 = make_action("a1");
    let h2 = make_action("a2");
    let h3 = make_action("a3");
    let h4 = make_action("a4");

    let erased = ErasedMenuItem::submenu(
        "Root",
        [
            ErasedMenuItem::submenu(
                "Left",
                [
                    ErasedMenuItem::with_handler("One", h1.clone()).id("id-1"),
                    ErasedMenuItem::separator(),
                    ErasedMenuItem::submenu(
                        "Inner",
                        [ErasedMenuItem::with_handler("Two", h2.clone()).id("id-2")],
                    ),
                    ErasedMenuItem::submenu("Empty", []),
                ],
            ),
            ErasedMenuItem::with_handler("Three", h3.clone()).id("id-3"),
            ErasedMenuItem::submenu(
                "Right",
                [ErasedMenuItem::with_handler("Four", h4.clone()).id("id-4")],
            ),
        ],
    );

    let expected = vec![
        ("Root", "sub"),
        ("Left", "sub"),
        ("One", "action"),
        ("", "sep"),
        ("Inner", "sub"),
        ("Two", "action"),
        ("Empty", "sub"),
        ("Three", "action"),
        ("Right", "sub"),
        ("Four", "action"),
    ];

    let cloned_erased = erased.clone();
    assert_eq!(walk_item_titles(&cloned_erased), expected);

    let typed: MenuItem<()> = erased.into_typed();
    assert_eq!(walk_item_titles(&typed), expected);

    // Verify O(1) handler preservation on nested leaves.
    let left_children = typed.children().unwrap()[0].children().unwrap();
    assert!(left_children[0].erased_action().unwrap().ptr_eq(&h1));
    assert!(left_children[2].children().unwrap()[0].erased_action().unwrap().ptr_eq(&h2));
    assert!(typed.children().unwrap()[1].erased_action().unwrap().ptr_eq(&h3));
    assert!(typed.children().unwrap()[2].children().unwrap()[0].erased_action().unwrap().ptr_eq(&h4));

    let typed_clone = typed.clone();
    assert_eq!(walk_item_titles(&typed_clone), expected);

    let mut actions = Vec::new();
    let desc = typed.split(&mut actions);
    assert_eq!(walk_desc_titles(&desc), expected);
    assert_eq!(actions.len(), 4);

    let desc_clone = desc.clone();
    assert_eq!(walk_desc_titles(&desc_clone), expected);

    let mut state = ();
    let mut tx = Tx::at(0.0);
    for action in &actions {
        action.call(&mut state, &mut tx);
    }
    assert_eq!(*log.lock().unwrap(), vec!["a1", "a2", "a3", "a4"]);
}

#[test]
fn deep_menu_item_and_description_clone_split_into_typed_and_drop_without_stack_overflow() {
    const DEPTH: usize = 20_000;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_for_thread = Arc::clone(&hits);

    std::thread::Builder::new()
        .name("deep-menu-stack-test".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            let leaf_handler = MenuActionHandler::new(move |_: &mut (), _: &mut Tx| {
                hits_for_thread.fetch_add(1, Ordering::Relaxed);
            });
            let mut erased = ErasedMenuItem::with_handler("leaf", leaf_handler.clone()).id("leaf");
            for i in 0..DEPTH {
                erased = ErasedMenuItem::submenu("sub", [erased]).id(if i == DEPTH - 1 {
                    "root"
                } else {
                    "sub"
                });
            }

            let erased_clone = erased.clone();
            let typed: MenuItem<()> = erased.into_typed();
            drop(erased_clone);

            let typed_clone = typed.clone();
            let mut actions = Vec::new();
            let desc = typed.split(&mut actions);
            assert_eq!(actions.len(), 1);

            let mut state = ();
            let mut tx = Tx::at(0.0);
            actions[0].call(&mut state, &mut tx);

            let desc_clone = desc.clone();

            // Verify depth and leaf identity iteratively.
            let mut cursor = &desc_clone;
            let mut levels = 0usize;
            while let EntryKind::Submenu(children) = &cursor.kind {
                assert_eq!(children.len(), 1);
                cursor = &children[0];
                levels += 1;
            }
            assert_eq!(levels, DEPTH);
            assert_eq!(cursor.meta.id, "leaf");
            assert!(matches!(cursor.kind, EntryKind::Action));

            // Drop Description, EntryKind, MenuItem, and ItemKind directly.
            let standalone_entry_kind = desc.kind;
            drop(standalone_entry_kind);
            drop(desc_clone);

            let standalone_item_kind = typed_clone.kind;
            drop(standalone_item_kind);
        })
        .expect("spawn deep-menu thread")
        .join()
        .expect("deep-menu operations must not overflow the stack");

    assert_eq!(hits.load(Ordering::Relaxed), 1);
}
