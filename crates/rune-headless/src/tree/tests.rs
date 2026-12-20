use std::rc::Rc;

use rune::{Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, Spring, col, edge, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, k: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == k {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, k))
}

#[test]
fn tree_drop_target_resolution_and_cycle_prevention() {
    // Branch splits into Before (<0.25), Into (0.25..=0.75), After (>0.75).
    assert_eq!(
        resolve_tree_drop("src", 0, true, 102.0, 100.0, 20.0, 0.25).position,
        TreeDropPosition::Before
    );
    assert_eq!(
        resolve_tree_drop("src", 0, true, 110.0, 100.0, 20.0, 0.25).position,
        TreeDropPosition::Into
    );
    assert_eq!(
        resolve_tree_drop("src", 0, true, 118.0, 100.0, 20.0, 0.25).position,
        TreeDropPosition::After
    );
    // Leaf splits strictly at 50% (never Into).
    assert_eq!(
        resolve_tree_drop("lib.rs", 1, false, 109.0, 100.0, 20.0, 0.25).position,
        TreeDropPosition::Before
    );
    assert_eq!(
        resolve_tree_drop("lib.rs", 1, false, 111.0, 100.0, 20.0, 0.25).position,
        TreeDropPosition::After
    );

    let mut st = TreeState::new();
    st.insert(None, "root".into(), true);
    st.insert(Some("root"), "sub".into(), true);
    st.insert(Some("sub"), "leaf".into(), false);
    st.insert(None, "other".into(), false);

    assert!(st.is_descendant("root", "leaf"));
    assert!(st.is_descendant("root", "sub"));
    assert!(!st.is_descendant("root", "root"));
    assert!(!st.is_descendant("leaf", "root"));

    assert!(!can_drop_tree_node(&st, "root", "root"));
    assert!(!can_drop_tree_node(&st, "root", "leaf"));
    assert!(!can_drop_tree_node(&st, "root", "missing"));
    assert!(can_drop_tree_node(&st, "root", "other"));
    assert!(can_drop_tree_node(&st, "other", "sub"));

    assert_eq!(
        resolve_tree_reparent(
            &st,
            &TreeDropTarget {
                target_id: "sub".into(),
                position: TreeDropPosition::Into,
                target_depth: 1,
            }
        ),
        Some((Some("sub".into()), 1))
    );
    assert_eq!(
        resolve_tree_reparent(
            &st,
            &TreeDropTarget {
                target_id: "other".into(),
                position: TreeDropPosition::Into,
                target_depth: 0,
            }
        ),
        None
    );
    assert_eq!(
        resolve_tree_reparent(
            &st,
            &TreeDropTarget {
                target_id: "root".into(),
                position: TreeDropPosition::After,
                target_depth: 0,
            }
        ),
        Some((None, 1))
    );
}

#[test]
fn headless_virtualized_tree_builder_navigates_and_exposes_aria() {
    struct App {
        tree: TreeState,
        opened: Vec<String>,
        toggled: Vec<(String, bool)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        Tree::new("files")
            .label("Project files")
            .container(col().size(240.0, 120.0))
            .estimated_row_height(24.0)
            .state(|a: &App| &a.tree, |a: &mut App| &mut a.tree)
            .render_row(|_: &App, r| row().size(240.0, 24.0).child(text(r.row.id.to_owned())))
            .on_activate(|a: &mut App, id, _| a.opened.push(id.to_owned()))
            .on_toggle(|a: &mut App, id, open, _| a.toggled.push((id.to_owned(), open)))
            .build(&s.tree)
    }

    let mut tree = TreeState::new();
    tree.insert(None, "src".into(), true);
    tree.insert(Some("src"), "lib.rs".into(), false);
    tree.insert(None, "README.md".into(), false);

    let mut rt = Runtime::new(
        App { tree, opened: Vec::new(), toggled: Vec::new() },
        view,
        (260.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    let root = find_a11y(&a11y, "files").expect("tree root");
    assert_eq!(root["role"], "tree");
    let src = find_a11y(&a11y, "files-item-src").expect("src item");
    assert_eq!(src["role"], "tree-item");
    assert_eq!(src["level"], 1);
    assert_eq!(src["position"], 1);
    assert_eq!(src["setSize"], 2);

    // Focus tree with Tab, Home -> src, Right -> expand, Down -> lib.rs, Enter -> open.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.016);
    for k in [Key::Home, Key::Right, Key::Down, Key::Enter] {
        rt.key(KeyEvent { key: k, mods: Mods::default() });
        rt.frame(0.032);
    }
    assert_eq!(rt.state.toggled, vec![("src".into(), true)]);
    assert_eq!(rt.state.opened, vec!["lib.rs".to_owned()]);
    assert_eq!(rt.state.tree.cursor(), Some("lib.rs"));

    // Type-erased helper mounts cleanly on another unrelated state struct.
    struct Other {
        t: TreeState,
    }
    let mut other_t = TreeState::new();
    other_t.insert(None, "only".into(), false);
    let mut rt2 = Runtime::new(
        Other { t: other_t },
        |s, _| {
            Tree::new("erased")
                .container(col().size(200.0, 80.0))
                .state_lens(
                    Rc::new(|sr| &sr.downcast::<Other>().t),
                    Rc::new(crate::pin_lens(|sa| &mut sa.downcast::<Other>().t)),
                )
                .render_row_erased(Rc::new(|_, r| row().size(200.0, 20.0).child(text(r.row.id.to_owned()))))
                .build(&s.t)
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    assert_eq!(find_a11y(&rt2.accessibility_json(), "erased-item-only").expect("only")["role"], "tree-item");
}

#[test]
fn headless_virtualized_tree_builder_default_and_explicit_growth() {
    let custom = GrowthSpec {
        spring: Spring::new(0.18, 0.0),
        edge: edge::FAST_FEATHER,
    };
    assert_ne!(custom, GrowthSpec::default());
    assert_eq!(Tree::new("files").growth_spec(), GrowthSpec::default());
    assert_eq!(Tree::new("files").growth(custom).growth_spec(), custom);

    struct Empty {
        tree: TreeState,
    }
    let mut empty_rt = Runtime::new(
        Empty { tree: TreeState::new() },
        |s, _| {
            Tree::new("empty")
                .container(col().size(200.0, 80.0))
                .state(|a: &Empty| &a.tree, |a: &mut Empty| &mut a.tree)
                .build(&s.tree)
        },
        (220.0, 100.0),
        Env::new(true, 1.0),
    );
    empty_rt.frame(0.0);
    assert_eq!(
        find_a11y(&empty_rt.accessibility_json(), "empty").expect("empty tree")["role"],
        "tree"
    );

    struct App {
        key: &'static str,
        growth: Option<GrowthSpec>,
        virtualized: bool,
        tree: TreeState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = Tree::new(s.key)
            .label("Entries")
            .container(col().size(240.0, 120.0))
            .estimated_row_height(24.0)
            .virtualized(s.virtualized)
            .state(|a: &App| &a.tree, |a: &mut App| &mut a.tree)
            .render_row(|_: &App, r| row().size(240.0, 24.0).child(text(r.row.id.to_owned())));
        if let Some(spec) = s.growth {
            builder = builder.growth(spec);
        }
        builder.build(&s.tree)
    }

    for (key, growth) in [("default-tree", None), ("custom-tree", Some(custom))] {
        let mut tree = TreeState::new();
        for i in 0..200 {
            assert!(tree.insert(None, format!("n{i}"), false));
        }
        let mut rt = Runtime::new(
            App { key, growth, virtualized: true, tree },
            view,
            (260.0, 140.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let a11y = rt.accessibility_json();
        assert_eq!(find_a11y(&a11y, key).expect("tree root")["role"], "tree");
        let first_key = tree_item_key(key, "n0");
        assert_eq!(find_a11y(&a11y, &first_key).expect("first item")["role"], "tree-item");

        let rows_key = format!("{key}-rows");
        let item_prefix = format!("{key}-item-");
        let elems = rt.elements();
        assert!(elems.iter().any(|e| e.key.as_deref() == Some(rows_key.as_str())));
        let mounted = elems
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(item_prefix.as_str())))
            .count();
        assert!(mounted > 0 && mounted < 200, "expected virtualized window for {key}, got {mounted}");
    }

    // Eager mode (.virtualized(false)) accepts an explicit .growth(..) without panicking.
    let mut eager_tree = TreeState::new();
    for i in 0..3 {
        assert!(eager_tree.insert(None, format!("e{i}"), false));
    }
    let mut eager_rt = Runtime::new(
        App { key: "eager-tree", growth: Some(custom), virtualized: false, tree: eager_tree },
        view,
        (260.0, 140.0),
        Env::new(true, 1.0),
    );
    eager_rt.frame(0.0);
    let eager_a11y = eager_rt.accessibility_json();
    assert_eq!(
        find_a11y(&eager_a11y, "eager-tree-item-e0").expect("eager item 0")["role"],
        "tree-item"
    );
    assert_eq!(
        find_a11y(&eager_a11y, "eager-tree-item-e2").expect("eager item 2")["role"],
        "tree-item"
    );
}

#[test]
fn decode_tree_key_filters_out_of_bounds_cursor_and_parent_row() {
    let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };
    let never = |_: usize| -> TreeNodeState { panic!("node_at must not run for out-of-bounds cursor") };

    assert_eq!(
        decode_tree_key(&key(Key::Enter), 3, Some(3), 5, false, false, never),
        TreeNavAction::Ignored
    );
    assert_eq!(
        decode_tree_key(&key(Key::Right), 3, Some(usize::MAX), 5, false, false, never),
        TreeNavAction::Move { row: 0, extend: false }
    );
    assert_eq!(
        decode_tree_key(&key(Key::Left), 3, Some(3), 5, false, false, never),
        TreeNavAction::Move { row: 0, extend: false }
    );

    let bad_parent = TreeNodeState {
        is_branch: false,
        expanded: false,
        has_visible_children: false,
        parent_row: Some(3),
    };
    assert_eq!(
        decode_tree_key(&key(Key::Left), 3, Some(1), 5, false, false, |_| bad_parent),
        TreeNavAction::Consume
    );
    let max_parent = TreeNodeState { parent_row: Some(usize::MAX), ..bad_parent };
    assert_eq!(
        decode_tree_key(&key(Key::Left), 3, Some(1), 5, false, false, |_| max_parent),
        TreeNavAction::Consume
    );
    let valid_parent = TreeNodeState { parent_row: Some(0), ..bad_parent };
    assert_eq!(
        decode_tree_key(&key(Key::Left), 3, Some(1), 5, false, false, |_| valid_parent),
        TreeNavAction::Move { row: 0, extend: false }
    );
}

#[test]
fn headless_tree_default_and_custom_labels_render_and_typeahead() {
    struct App {
        counter: usize,
        tree: TreeState,
        selected: Vec<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().child(text(s.counter.to_string())).child(
            Tree::new("files")
                .container(col().size(240.0, 160.0))
                .estimated_row_height(24.0)
                .state(|a: &App| &a.tree, |a: &mut App| &mut a.tree)
                // Omit child text so accessible names prove `TreeRows::item` uses `row.id`.
                .render_row(|_: &App, _| row().size(240.0, 24.0))
                .on_select(|a: &mut App, id, _| a.selected.push(id.to_owned()))
                .build(&s.tree),
        )
    }

    let mut tree = TreeState::new();
    assert!(tree.insert(None, "folder".into(), true));
    assert!(tree.insert(Some("folder"), "hidden-item".into(), false));
    assert!(tree.insert(None, "alpha.rs".into(), false));
    assert!(tree.insert(None, "zebra.md".into(), false));

    let mut rt = Runtime::new(
        App {
            counter: 0,
            tree,
            selected: Vec::new(),
        },
        view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a11y = rt.accessibility_json();
    assert_eq!(
        find_a11y(&a11y, "files-item-folder").expect("folder")["name"],
        "folder"
    );
    assert_eq!(
        find_a11y(&a11y, "files-item-alpha.rs").expect("alpha")["name"],
        "alpha.rs"
    );
    assert_eq!(
        find_a11y(&a11y, "files-item-zebra.md").expect("zebra")["name"],
        "zebra.md"
    );
    assert!(find_a11y(&a11y, "files-item-hidden-item").is_none());

    // Unrelated sibling update keeps default accessible labels intact without mounting closed rows.
    rt.update(|a, _| a.counter += 1);
    rt.frame(0.016);
    let a11y = rt.accessibility_json();
    assert_eq!(
        find_a11y(&a11y, "files-item-folder").expect("folder")["name"],
        "folder"
    );
    assert_eq!(
        find_a11y(&a11y, "files-item-zebra.md").expect("zebra")["name"],
        "zebra.md"
    );
    assert!(find_a11y(&a11y, "files-item-hidden-item").is_none());

    let press = |rt: &mut Runtime<App>, key: Key| {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(0.016);
    };
    press(&mut rt, Key::Tab);

    // Descendants inside a closed branch are ignored by type-ahead until expanded.
    press(&mut rt, Key::Text("h".into()));
    assert_eq!(rt.state.tree.cursor(), None);

    rt.state.tree.type_ahead_mut().reset();
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.state.tree.cursor(), Some("zebra.md"));

    rt.state.tree.type_ahead_mut().reset();
    press(&mut rt, Key::Text("f".into()));
    assert_eq!(rt.state.tree.cursor(), Some("folder"));
    press(&mut rt, Key::Right);
    assert!(rt.state.tree.is_expanded("folder"));

    rt.state.tree.type_ahead_mut().reset();
    press(&mut rt, Key::Text("h".into()));
    assert_eq!(rt.state.tree.cursor(), Some("hidden-item"));

    // Mutating `TreeState` before the next build is visible immediately to default-label type-ahead.
    rt.state.tree.type_ahead_mut().reset();
    assert!(rt.state.tree.insert(None, "mango.rs".into(), false));
    rt.key(KeyEvent {
        key: Key::Text("m".into()),
        mods: Mods::default(),
    });
    assert_eq!(rt.state.tree.cursor(), Some("hidden-item"));
    rt.frame(0.016);
    assert_eq!(rt.state.tree.cursor(), Some("mango.rs"));
    assert_eq!(
        find_a11y(&rt.accessibility_json(), "files-item-mango.rs").expect("mango")["name"],
        "mango.rs"
    );
    assert_eq!(
        rt.state.selected,
        ["zebra.md", "folder", "hidden-item", "mango.rs"]
    );

    // Eager mode with `node_label` unset also exposes node IDs as accessible names.
    let mut eager_tree = TreeState::new();
    assert!(eager_tree.insert(None, "first".into(), false));
    assert!(eager_tree.insert(None, "second".into(), false));
    let mut eager_rt = Runtime::new(
        eager_tree,
        |t, _| {
            Tree::new("eager")
                .container(col().size(240.0, 120.0))
                .virtualized(false)
                .build(t)
        },
        (260.0, 140.0),
        Env::new(true, 1.0),
    );
    eager_rt.frame(0.0);
    let eager_a11y = eager_rt.accessibility_json();
    assert_eq!(
        find_a11y(&eager_a11y, "eager-item-first").expect("first")["name"],
        "first"
    );
    assert_eq!(
        find_a11y(&eager_a11y, "eager-item-second").expect("second")["name"],
        "second"
    );

    // Explicit `node_label` continues to drive both accessible names and type-ahead navigation.
    let mut custom_tree = TreeState::new();
    assert!(custom_tree.insert(None, "a".into(), false));
    assert!(custom_tree.insert(None, "b".into(), false));
    let mut custom_rt = Runtime::new(
        custom_tree,
        |t, _| {
            Tree::new("custom")
                .container(col().size(240.0, 120.0))
                .estimated_row_height(24.0)
                .state(|t: &TreeState| t, |t: &mut TreeState| t)
                .node_label(|_, id| match id {
                    "a" => "Zebra".into(),
                    "b" => "Apple".into(),
                    _ => id.to_owned(),
                })
                .render_row(|_: &TreeState, _| row().size(240.0, 24.0))
                .build(t)
        },
        (260.0, 140.0),
        Env::new(true, 1.0),
    );
    custom_rt.frame(0.0);
    let custom_a11y = custom_rt.accessibility_json();
    assert_eq!(
        find_a11y(&custom_a11y, "custom-item-a").expect("a")["name"],
        "Zebra"
    );
    assert_eq!(
        find_a11y(&custom_a11y, "custom-item-b").expect("b")["name"],
        "Apple"
    );
    custom_rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    custom_rt.frame(0.016);
    custom_rt.key(KeyEvent {
        key: Key::Text("z".into()),
        mods: Mods::default(),
    });
    custom_rt.frame(0.016);
    assert_eq!(custom_rt.state.cursor(), Some("a"));
    custom_rt.state.type_ahead_mut().reset();
    custom_rt.key(KeyEvent {
        key: Key::Text("a".into()),
        mods: Mods::default(),
    });
    custom_rt.frame(0.016);
    assert_eq!(custom_rt.state.cursor(), Some("b"));
}
