use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, row, text};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key { return Some(v); }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn flatten_visible_computes_depth_and_sibling_positions() {
    let children: [&[usize]; 5] = [&[1, 2, 3], &[], &[], &[], &[]];
    let flat = flatten_visible(&[0, 4], |n| children[n], |n| n == 0, |n| n != 2);
    assert_eq!(
        flat,
        vec![
            VisibleTreeRow { node: 0, depth: 0, pos_in_set: 1, set_size: 2 },
            VisibleTreeRow { node: 1, depth: 1, pos_in_set: 1, set_size: 2 },
            VisibleTreeRow { node: 3, depth: 1, pos_in_set: 2, set_size: 2 },
            VisibleTreeRow { node: 4, depth: 0, pos_in_set: 2, set_size: 2 },
        ]
    );
}

#[test]
fn tree_state_keyboard_expand_child_collapse_parent_home_end_and_typeahead() {
    let mut st = TreeState::new();
    assert!(st.insert(None, "src".into(), true));
    assert!(st.insert(Some("src"), "alpha.rs".into(), false));
    assert!(st.insert(Some("src"), "beta.rs".into(), false));
    assert!(st.insert(None, "readme".into(), false));
    let labels = ["src", "alpha.rs", "beta.rs", "readme"];
    let mut tx = Tx::default();
    let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };

    assert_eq!(st.handle_key(&key(Key::Home), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("src"));
    assert_eq!(st.visible_len(), 2);

    assert_eq!(st.handle_key(&key(Key::Right), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert!(st.is_expanded("src"));
    assert_eq!(st.visible_len(), 4);
    assert_eq!(st.sibling_position(1), Some((1, 2)));
    assert_eq!(st.sibling_position(2), Some((2, 2)));

    assert_eq!(st.handle_key(&key(Key::Right), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("alpha.rs"));

    assert_eq!(st.handle_key(&key(Key::Text("b".into())), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("beta.rs"));

    assert_eq!(
        st.handle_key(&key(Key::Enter), &|i| labels[i], &mut tx),
        TreeKey::Open("beta.rs".into())
    );

    assert_eq!(st.handle_key(&key(Key::Left), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("src"));
    assert_eq!(st.handle_key(&key(Key::Left), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert!(!st.is_expanded("src"));

    assert_eq!(st.handle_key(&key(Key::End), &|i| labels[i], &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("readme"));
}

#[test]
fn aria_tree_and_tree_item_wire_level_expanded_selected_and_set_pos() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let folder = TreeRow::new("src", 0).expanded(Some(true)).selected(false);
        let file = TreeRow::new("lib", 1).selected(true);
        aria_tree(col().key("files"), Some("Files"), true, Some("lib"))
            .child(TreeItemAria::from_row(&folder).label("src").position(1, 2).apply(row().key("src").size(100.0, 20.0).child(text("src"))))
            .child(TreeItemAria::from_row(&file).label("lib.rs").position(1, 1).apply(row().key("lib").size(100.0, 20.0).child(text("lib.rs"))))
    }

    let mut rt = Runtime::new((), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let root = find_a11y(&tree, "files").expect("tree root");
    assert_eq!(root["role"], "tree");
    assert_eq!(root["activeDescendant"], "lib");
    let src = find_a11y(&tree, "src").expect("src item");
    assert_eq!(src["role"], "tree-item");
    assert_eq!(src["level"], 1);
    assert_eq!(src["position"], 1);
    let lib = find_a11y(&tree, "lib").expect("lib item");
    assert_eq!(lib["level"], 2);
}

#[test]
fn inline_edit_stem_selection_handles_files_dotfiles_multidot_unicode_and_branches() {
    let mut st = TreeState::new();
    assert!(st.insert(None, "src".into(), true));
    assert!(st.insert(None, "v1.0".into(), true));
    assert!(st.insert(Some("src"), "src/main.rs".into(), false));
    assert!(st.insert(Some("src"), "src/archive.tar.gz".into(), false));
    assert!(st.insert(Some("src"), "src/.gitignore".into(), false));
    assert!(st.insert(Some("src"), "src/.env.local".into(), false));
    assert!(st.insert(Some("src"), "src/Makefile".into(), false));
    assert!(st.insert(Some("src"), "src/café.rs".into(), false));

    // Missing node returns false and does not open editing.
    assert!(!st.begin_edit("missing", "missing.rs"));
    assert!(!st.begin_edit_stem("missing", "missing.rs"));
    assert_eq!(st.editing(), None);

    // Leaf file with extension selects stem only.
    assert!(st.begin_edit_stem("src/main.rs", "main.rs"));
    assert_eq!(st.editing(), Some("src/main.rs"));
    assert!(st.is_editing("src/main.rs"));
    assert!(!st.is_editing("src"));
    assert_eq!(st.editor().unwrap().selected(), "main");

    // Multi-dot file selects up to the last dot.
    assert!(st.begin_edit_stem("src/archive.tar.gz", "archive.tar.gz"));
    assert_eq!(st.editor().unwrap().selected(), "archive.tar");

    // Leading-dot dotfile selects full name; dotfile with secondary extension selects stem.
    assert!(st.begin_edit_stem("src/.gitignore", ".gitignore"));
    assert_eq!(st.editor().unwrap().selected(), ".gitignore");
    assert!(st.begin_edit_stem("src/.env.local", ".env.local"));
    assert_eq!(st.editor().unwrap().selected(), ".env");

    // Extensionless and Unicode filenames select cleanly on char boundaries.
    assert!(st.begin_edit_stem("src/Makefile", "Makefile"));
    assert_eq!(st.editor().unwrap().selected(), "Makefile");
    assert!(st.begin_edit_stem("src/café.rs", "café.rs"));
    assert_eq!(st.editor().unwrap().selected(), "café");

    // Branches (folders, even dotted empty branches) select their full name.
    assert!(st.begin_edit_stem("v1.0", "v1.0"));
    assert_eq!(st.editor().unwrap().selected(), "v1.0");

    // begin_edit on a leaf selects the full name including extension.
    assert!(st.begin_edit("src/main.rs", "main.rs"));
    assert_eq!(st.editor().unwrap().selected(), "main.rs");

    // A failed begin_edit on a missing node leaves the active edit untouched.
    assert!(!st.begin_edit("nope", "nope"));
    assert_eq!(st.editing(), Some("src/main.rs"));
}

#[test]
fn inline_edit_lifecycle_focus_request_row_flag_and_clear() {
    let mut st = TreeState::new();
    st.insert(None, "a".into(), false);
    st.insert(None, "b".into(), false);

    assert!(!st.take_edit_focus_request());
    assert!(st.begin_edit("a", "alpha.rs"));
    assert!(st.take_edit_focus_request(), "one-shot focus request consumed once");
    assert!(!st.take_edit_focus_request(), "second call returns false");

    // TreeRow snapshot reflects editing state only on the edited row.
    assert!(st.row(0).unwrap().1.is_editing());
    assert!(!st.row(1).unwrap().1.is_editing());
    assert!(TreeRow::new("custom", 0).editing(true).is_editing());
    assert!(!TreeRow::new("custom", 0).is_editing());

    // editor_mut updates the draft and take_edit returns (id, draft) and clears state.
    st.editor_mut().unwrap().text = "renamed.rs".into();
    assert_eq!(st.take_edit(), Some(("a".into(), "renamed.rs".into())));
    assert_eq!(st.editing(), None);
    assert!(st.editor().is_none());
    assert_eq!(st.take_edit(), None);

    // cancel_edit returns the cancelled id and clears state.
    assert!(st.begin_edit("b", "beta.rs"));
    assert_eq!(st.cancel_edit(), Some("b".into()));
    assert_eq!(st.editing(), None);
    assert_eq!(st.cancel_edit(), None);

    // TreeState::clear clears active edit state along with nodes.
    assert!(st.begin_edit("a", "alpha.rs"));
    st.clear();
    assert_eq!(st.editing(), None);
    assert!(st.editor().is_none());
    assert!(!st.take_edit_focus_request());
}

#[test]
fn click_row_outcome_distinguishes_plain_branch_and_multi_select_clicks() {
    let mut st = TreeState::new();
    st.set_multi(true);
    st.insert(None, "dir".into(), true);
    st.insert(Some("dir"), "dir/a.rs".into(), false);
    st.insert(None, "b.rs".into(), false);

    assert_eq!(st.click_row_outcome("missing", false, Mods::NONE), (false, None));
    assert_eq!(st.click_row_outcome("dir", true, Mods::NONE), (true, Some(true)));
    assert_eq!(st.click_row_outcome("dir/a.rs", false, Mods::NONE), (true, None));
    assert_eq!(
        st.click_row_outcome("b.rs", false, Mods { shift: true, ..Mods::NONE }),
        (false, None),
    );
    assert_eq!(
        st.click_row_outcome("dir", true, Mods { cmd: true, ..Mods::NONE }),
        (false, None),
    );
    assert!(st.is_expanded("dir"), "Cmd-click in multi-select does not collapse branch");
    assert_eq!(st.click_row_outcome("dir", true, Mods::NONE), (true, Some(false)));
}

#[test]
fn inline_edit_rejects_filtered_out_nodes_and_clears_when_hidden_by_filter_or_collapse() {
    let mut st = TreeState::new();
    st.insert(None, "src".into(), true);
    st.insert(Some("src"), "src/main.rs".into(), false);
    st.insert(Some("src"), "src/lib.rs".into(), false);
    st.insert(None, "readme".into(), false);

    let ids = ["src", "src/main.rs", "src/lib.rs", "readme"];

    // Filter down to `readme` only: editing filtered-out nodes must fail without unhiding them.
    st.filter(&|i| ids[i] == "readme");
    assert!(!st.begin_edit("src/main.rs", "main.rs"));
    assert!(!st.begin_edit_stem("src/lib.rs", "lib.rs"));
    assert_eq!(st.editing(), None);
    assert_eq!(st.visible_row("src/main.rs"), None, "failed begin_edit must not unhide filtered node");

    // Editing a visible filtered node succeeds, and refiltering it away clears edit state.
    assert!(st.begin_edit("readme", "readme"));
    assert_eq!(st.editing(), Some("readme"));
    st.filter(&|i| ids[i] == "src/main.rs");
    assert_eq!(st.editing(), None, "filtering out the edited node clears edit state");

    // Clearing a filter when the edited node's parent was closed clears edit state.
    assert!(st.begin_edit("src/main.rs", "main.rs"));
    assert_eq!(st.editing(), Some("src/main.rs"));
    st.clear_filter();
    assert_eq!(st.editing(), None, "clear_filter hiding edited node under closed parent clears edit state");

    // Collapsing a parent folder (or collapse_all) clears edit on a descendant.
    assert!(st.begin_edit_stem("src/main.rs", "main.rs"));
    assert!(st.is_expanded("src"), "begin_edit expands collapsed parent so row is visible");
    assert!(st.visible_row("src/main.rs").is_some());
    st.set_expanded("src", false);
    assert_eq!(st.editing(), None, "collapsing parent clears descendant edit state");

    assert!(st.begin_edit_stem("src/lib.rs", "lib.rs"));
    st.collapse_all();
    assert_eq!(st.editing(), None, "collapse_all clears descendant edit state");

    // Filtered folder with no matching children must never emit TreeKey::Open on Enter or Space.
    st.filter(&|i| ids[i] == "src");
    st.select("src");
    assert_eq!(st.row(0).unwrap().1.expanded, None);
    let mut tx = Tx::default();
    assert_eq!(
        st.handle_key(&KeyEvent { key: Key::Enter, mods: Mods::NONE }, &|i| ids[i], &mut tx),
        TreeKey::Handled,
        "Enter on filtered folder without matching children must not open it as a file",
    );
    assert_eq!(
        st.handle_key(&KeyEvent { key: Key::Text(" ".into()), mods: Mods::NONE }, &|i| ids[i], &mut tx),
        TreeKey::Handled,
        "Space on filtered folder without matching children must not open it as a file",
    );
}

#[test]
fn clear_preserves_rtl_and_collapse_all_collapses_deep_chain_in_one_pass() {
    let mut st = TreeState::new();
    st.set_key("custom".into());
    st.set_multi(false);
    st.set_right_to_left(true);
    st.insert(None, "root".into(), true);
    st.insert(Some("root"), "child".into(), false);
    st.clear();

    assert_eq!(st.key_str(), "custom");
    assert!(!st.is_multi());
    st.insert(None, "root".into(), true);
    st.insert(Some("root"), "child".into(), false);
    st.select("root");
    assert!(!st.is_expanded("root"));

    let mut tx = Tx::default();
    let labels = ["root", "child"];
    // In RTL mode, ArrowLeft expands a collapsed branch.
    assert_eq!(
        st.handle_key(&KeyEvent { key: Key::Left, mods: Mods::NONE }, &|i| labels[i], &mut tx),
        TreeKey::Handled,
    );
    assert!(st.is_expanded("root"), "TreeState::clear must preserve rtl");

    // Deep single-select chain: collapse_all moves selection/cursor/anchor to root and clears descendant edit.
    let mut deep = TreeState::new();
    let depth = 500;
    let mut parent: Option<String> = None;
    for i in 0..depth {
        let id = format!("n{i}");
        deep.insert(parent.as_deref(), id.clone(), i + 1 < depth);
        if let Some(p) = &parent {
            deep.set_expanded(p, true);
        }
        parent = Some(id);
    }
    let deepest = format!("n{}", depth - 1);
    deep.select(&deepest);
    assert!(deep.begin_edit(&deepest, &deepest));
    deep.collapse_all();
    assert_eq!(deep.visible_len(), 1);
    assert_eq!(deep.cursor(), Some("n0"));
    assert_eq!(deep.selected().collect::<Vec<_>>(), vec!["n0"]);
    assert_eq!(deep.editing(), None);
    for i in 0..depth {
        assert!(!deep.is_expanded(&format!("n{i}")));
    }

    // Root edit survives collapse_all; multi-select preserves selection while lifting cursor & anchor to roots.
    assert!(deep.begin_edit("n0", "n0"));
    deep.collapse_all();
    assert_eq!(deep.editing(), Some("n0"), "collapse_all keeps root edit intact");

    let mut multi = TreeState::new();
    multi.set_multi(true);
    multi.insert(None, "a".into(), true);
    multi.insert(Some("a"), "a/1".into(), false);
    multi.insert(None, "b".into(), true);
    multi.insert(Some("b"), "b/1".into(), false);
    multi.expand_all();
    multi.set_selected("a/1", true);
    multi.click("b/1", Mods { cmd: true, ..Mods::NONE });
    multi.collapse_all();
    assert_eq!(multi.cursor(), Some("b"));
    assert!(multi.is_selected("a/1"));
    assert!(multi.is_selected("b/1"));
    assert!(!multi.is_expanded("a"));
    assert!(!multi.is_expanded("b"));
}
