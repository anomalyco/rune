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
fn clear_preserves_rtl_and_collapse_all_hoists_in_one_pass() {
    let mut st = TreeState::new();
    st.set_right_to_left(true);
    st.insert(None, "r".into(), true);
    st.clear();
    assert!(st.rtl, "clear() must preserve rtl");

    st.insert(None, "r".into(), true);
    st.insert(Some("r"), "m".into(), true);
    st.insert(Some("m"), "c".into(), false);
    st.set_expanded("r", true);
    st.set_expanded("m", true);
    st.select("c");
    assert!(st.begin_edit("c", "c"));

    st.collapse_all();
    assert!(!st.is_expanded("r") && !st.is_expanded("m"));
    assert_eq!(st.cursor(), Some("r"));
    assert!(st.is_selected("r") && !st.is_selected("c"));
    assert_eq!(st.anchor, Some(0));
    assert_eq!(st.editing(), None);

    // Filtered collapse_all closes `filter.closed` without clearing `node.open`.
    st.set_expanded("r", true);
    let labels = ["r", "m", "c"];
    st.filter(&|i| labels[i] == "c");
    assert!(st.is_expanded("r"));
    st.collapse_all();
    assert!(!st.is_expanded("r"));
    assert!(st.nodes[0].open, "filtered collapse_all must preserve underlying node.open");
    st.clear_filter();
    assert!(st.is_expanded("r"));

    // Even when all ancestors are already closed, `collapse_all` hoists cursor/selection/anchor.
    st.collapse_all();
    assert!(!st.is_expanded("r") && !st.is_expanded("m"));
    st.select("c");
    assert_eq!(st.cursor(), Some("c"));
    assert!(st.is_selected("c") && !st.is_selected("r"));
    st.collapse_all();
    assert_eq!(st.cursor(), Some("r"));
    assert!(st.is_selected("r") && !st.is_selected("c"));
    assert_eq!(st.anchor, Some(0));
}

#[test]
fn visible_version_tracks_order_changes_and_stays_unique_across_replacements() {
    let populate = |st: &mut TreeState| {
        assert!(st.insert(None, "a".into(), true));
        assert!(st.insert(Some("a"), "a/1".into(), false));
        assert!(st.insert(None, "b".into(), true));
        assert!(st.insert(Some("b"), "b/1".into(), false));
    };

    let mut st = TreeState::new();
    populate(&mut st);
    let v0 = st.visible_version();
    assert_ne!(v0, 0);
    assert_eq!(st.visible_version(), v0);

    // Selection, cursor, and inline edit on an already-visible row keep the same version.
    st.select("a");
    st.set_multi(true);
    st.set_selected("b", true);
    assert!(st.begin_edit("a", "a"));
    assert_eq!(st.cancel_edit().as_deref(), Some("a"));
    st.clear_selection();
    assert_eq!(st.visible_version(), v0);

    // No-op collapse_all when all branches are closed and cursor/anchor are already roots.
    st.select("a");
    st.collapse_all();
    assert_eq!(st.visible_version(), v0);

    // Expanding and equal-count swap between expanded folders both produce fresh versions.
    st.set_expanded("a", true);
    assert_eq!(st.visible_len(), 3);
    let v_open_a = st.visible_version();
    assert_ne!(v_open_a, v0);

    st.set_expanded("a", false);
    st.set_expanded("b", true);
    assert_eq!(st.visible_len(), 3);
    let v_open_b = st.visible_version();
    assert_ne!(v_open_b, v_open_a);

    // Reordering without changing visible count produces a fresh version.
    st.sort_by(&mut |x, y| y.cmp(&x));
    assert_eq!(st.visible_len(), 3);
    let v_sorted = st.visible_version();
    assert_ne!(v_sorted, v_open_b);

    // Equal-count filter swaps and clearing the filter each produce fresh versions.
    st.filter(&|i| i == 1);
    assert_eq!(st.visible_len(), 2);
    let v_filter_a = st.visible_version();
    assert_ne!(v_filter_a, v_sorted);

    st.filter(&|i| i == 3);
    assert_eq!(st.visible_len(), 2);
    let v_filter_b = st.visible_version();
    assert_ne!(v_filter_b, v_filter_a);

    st.clear_filter();
    let v_unfiltered = st.visible_version();
    assert_ne!(v_unfiltered, v_filter_b);

    // Clearing and replacing with a fresh TreeState of identical nodes produce fresh versions.
    st.clear();
    let v_cleared = st.visible_version();
    assert_ne!(v_cleared, v_unfiltered);
    populate(&mut st);
    let v_rebuilt = st.visible_version();
    assert_ne!(v_rebuilt, v_cleared);
    assert_ne!(v_rebuilt, v0);

    let mut fresh = TreeState::new();
    populate(&mut fresh);
    let v_fresh = fresh.visible_version();
    assert_ne!(v_fresh, v_rebuilt);
    assert_ne!(v_fresh, v0);
}

#[test]
fn sibling_position_binary_search_and_filtered_scan() {
    let mut st = TreeState::new();
    assert_eq!(st.sibling_position(0), None);

    assert!(st.insert(None, "r0".into(), true));
    assert_eq!(st.sibling_position(0), Some((1, 1)));
    assert_eq!(st.sibling_position(1), None);

    assert!(st.insert(Some("r0"), "r0_a".into(), false));
    assert!(st.insert(Some("r0"), "r0_b".into(), true));
    assert!(st.insert(Some("r0_b"), "r0_b_0".into(), false));
    assert!(st.insert(Some("r0_b"), "r0_b_1".into(), false));
    assert!(st.insert(Some("r0"), "r0_c".into(), true));
    assert!(st.insert(Some("r0_c"), "r0_c_hidden".into(), false));
    assert!(st.insert(Some("r0"), "r0_d".into(), false));
    assert!(st.insert(None, "r1".into(), true));
    assert!(st.insert(Some("r1"), "r1_hidden".into(), false));
    assert!(st.insert(None, "r2".into(), false));
    st.set_expanded("r0", true);
    st.set_expanded("r0_b", true);

    let assert_rows = |st: &TreeState, expected: &[(&str, (usize, usize))]| {
        assert_eq!(st.visible_len(), expected.len());
        for (row, &(id, pos)) in expected.iter().enumerate() {
            assert_eq!(st.visible_id(row), Some(id));
            assert_eq!(st.sibling_position(row), Some(pos), "row {row} ({id})");
        }
        assert_eq!(st.sibling_position(expected.len()), None);
    };

    assert_rows(
        &st,
        &[
            ("r0", (1, 3)),
            ("r0_a", (1, 4)),
            ("r0_b", (2, 4)),
            ("r0_b_0", (1, 2)),
            ("r0_b_1", (2, 2)),
            ("r0_c", (3, 4)),
            ("r0_d", (4, 4)),
            ("r1", (2, 3)),
            ("r2", (3, 3)),
        ],
    );

    // Reordering invalidates the cached row map so binary search tracks sorted DFS positions.
    let ids: Vec<String> = (0..st.len()).map(|i| st.id_of(i).to_owned()).collect();
    st.sort_by(&mut |a, b| ids[b].cmp(&ids[a]));
    let sorted = [
        ("r2", (1, 3)),
        ("r1", (2, 3)),
        ("r0", (3, 3)),
        ("r0_d", (1, 4)),
        ("r0_c", (2, 4)),
        ("r0_b", (3, 4)),
        ("r0_b_1", (1, 2)),
        ("r0_b_0", (2, 2)),
        ("r0_a", (4, 4)),
    ];
    assert_rows(&st, &sorted);

    // Filtering hides intervening siblings (`row_of == usize::MAX`), using the filtered scan.
    st.filter(&|i| matches!(ids[i].as_str(), "r2" | "r0_d" | "r0_a"));
    assert_rows(
        &st,
        &[
            ("r2", (1, 2)),
            ("r0", (2, 2)),
            ("r0_d", (1, 2)),
            ("r0_a", (2, 2)),
        ],
    );

    st.set_expanded("r0", false);
    assert_rows(&st, &[("r2", (1, 2)), ("r0", (2, 2))]);

    st.clear_filter();
    assert_rows(&st, &sorted);

    // Wide sibling group with expanded subtrees exercises multi-step binary search.
    let mut wide = TreeState::new();
    for k in 0..128 {
        let root = format!("root-{k:03}");
        assert!(wide.insert(None, root.clone(), k % 4 == 0));
        if k % 4 == 0 {
            assert!(wide.insert(Some(&root), format!("{root}-c0"), false));
            assert!(wide.insert(Some(&root), format!("{root}-c1"), false));
            wide.set_expanded(&root, true);
        }
    }
    let mut vis_row = 0;
    for k in 0..128 {
        assert_eq!(wide.sibling_position(vis_row), Some((k + 1, 128)));
        vis_row += 1;
        if k % 4 == 0 {
            assert_eq!(wide.sibling_position(vis_row), Some((1, 2)));
            vis_row += 1;
            assert_eq!(wide.sibling_position(vis_row), Some((2, 2)));
            vis_row += 1;
        }
    }
    assert_eq!(wide.visible_len(), vis_row);
    assert_eq!(wide.sibling_position(vis_row), None);
}

#[test]
fn handle_key_with_default_labels_matches_live_node_ids() {
    let mut st = TreeState::new();
    assert!(st.insert(None, "alpha".into(), false));
    assert!(st.insert(None, "beta".into(), false));
    assert!(st.insert(None, "bravo".into(), false));
    assert!(st.insert(None, "dir".into(), true));
    assert!(st.insert(Some("dir"), "delta".into(), false));

    let mut tx = Tx::default();
    let key = |k: Key| KeyEvent {
        key: k,
        mods: Mods::default(),
    };

    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Text("b".into())), &mut tx),
        TreeKey::Handled
    );
    assert_eq!(st.cursor(), Some("beta"));

    // Repeating the same letter cycles to the next matching visible node ID.
    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Text("b".into())), &mut tx),
        TreeKey::Handled
    );
    assert_eq!(st.cursor(), Some("bravo"));

    // Multi-character prefix matches and unmatched queries leave the cursor unchanged.
    st.type_ahead_mut().reset();
    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Text("al".into())), &mut tx),
        TreeKey::Handled
    );
    assert_eq!(st.cursor(), Some("alpha"));

    st.type_ahead_mut().reset();
    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Text("z".into())), &mut tx),
        TreeKey::Handled
    );
    assert_eq!(st.cursor(), Some("alpha"));

    // Newly inserted nodes are immediately searchable without rebuilding a label snapshot.
    assert!(st.insert(None, "zebra".into(), false));
    st.type_ahead_mut().reset();
    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Text("z".into())), &mut tx),
        TreeKey::Handled
    );
    assert_eq!(st.cursor(), Some("zebra"));

    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Enter), &mut tx),
        TreeKey::Open("zebra".into())
    );
    assert_eq!(
        st.handle_key_with_default_labels(&key(Key::Escape), &mut tx),
        TreeKey::Ignored
    );
}

#[test]
fn disabled_nodes_are_skipped_by_click_selection_navigation_and_typeahead() {
    let mut st = TreeState::new();
    st.set_multi(true);
    assert!(st.insert(None, "alpha".into(), false));
    assert!(st.insert(None, "beta".into(), true));
    assert!(st.insert(Some("beta"), "beta_child".into(), false));
    assert!(st.insert(None, "gamma".into(), false));

    // Disabling a selected node clears its selection and reflects on TreeRow.
    st.select("beta");
    assert!(st.is_selected("beta"));
    assert!(st.set_disabled("beta", true));
    assert!(!st.set_disabled("beta", true));
    assert!(!st.set_disabled("missing", true));
    assert!(st.is_disabled("beta"));
    assert!(!st.is_selected("beta"));
    assert!(st.row(1).expect("beta row").1.is_disabled());

    // Click and range selection skip disabled nodes.
    assert!(!st.click("beta", Mods::default()));
    assert!(!st.is_selected("beta"));
    assert!(st.click("alpha", Mods::default()));
    st.select_range("gamma");
    assert!(st.is_selected("alpha"));
    assert!(!st.is_selected("beta"));
    assert!(st.is_selected("gamma"));

    // Down and Up hop over disabled rows; SelectAll skips disabled rows; typeahead skips.
    let mut tx = Tx::default();
    let key = |k: Key| KeyEvent { key: k, mods: Mods::NONE };
    assert!(st.click("alpha", Mods::NONE));
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Down), &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("gamma"));
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Up), &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("alpha"));

    st.type_ahead_mut().reset();
    assert_eq!(st.type_select("b", &|i| st.id_of(i)), None);

    let cmd = Mods { cmd: true, ..Mods::NONE };
    st.clear_selection();
    assert_eq!(
        st.handle_key_with_default_labels(&KeyEvent { key: Key::Command('a'), mods: cmd }, &mut tx),
        TreeKey::Handled
    );
    assert!(st.is_selected("alpha") && !st.is_selected("beta") && st.is_selected("gamma"));

    // TreeItemAria preserves its 5 fields; TreeItemAriaExt adds checked, controls, disabled.
    let base = TreeItemAria { label: Some("Beta"), level: 1, expanded: Some(false), selected: false, pos_in_set: Some((2, 3)) };
    let ext = base.checked(Some(true)).controls("beta-group").disabled(true);
    assert_eq!(ext.base, base);
    let _el = ext.apply(row());
    let _from_row = TreeItemAriaExt::from_row(&st.row(1).unwrap().1).apply(row());
}

#[test]
fn right_and_left_arrow_navigation_stays_within_branch_when_children_or_parent_disabled() {
    let mut st = TreeState::new();
    assert!(st.insert(None, "before".into(), false));
    assert!(st.insert(None, "parent".into(), true));
    assert!(st.insert(Some("parent"), "only_child".into(), false));
    assert!(st.insert(None, "after".into(), false));
    assert!(st.set_disabled("only_child", true));

    let mut tx = Tx::default();
    let key = |k: Key| KeyEvent { key: k, mods: Mods::NONE };
    assert!(st.click("parent", Mods::NONE));
    // Right expands "parent"; pressing Right again must stay on "parent" instead of jumping to "after".
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert!(st.is_expanded("parent"));
    assert_eq!(st.cursor(), Some("parent"));
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("parent"));

    // Adding an enabled second child lets Right skip the disabled first child inside the branch.
    assert!(st.insert(Some("parent"), "enabled_child".into(), false));
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("enabled_child"));

    // Disabling "parent" makes Left stay on "enabled_child" instead of jumping to sibling "before".
    assert!(st.set_disabled("parent", true));
    assert_eq!(st.handle_key_with_default_labels(&key(Key::Left), &mut tx), TreeKey::Handled);
    assert_eq!(st.cursor(), Some("enabled_child"));

    // When an enabled grandparent exists, Left skips the disabled parent directly to the grandparent.
    let mut nested = TreeState::new();
    assert!(nested.insert(None, "prev_root".into(), false));
    assert!(nested.insert(None, "gp".into(), true));
    assert!(nested.insert(Some("gp"), "mid".into(), true));
    assert!(nested.insert(Some("mid"), "leaf".into(), false));
    assert!(nested.click("gp", Mods::NONE));
    assert_eq!(nested.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(nested.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(nested.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(nested.handle_key_with_default_labels(&key(Key::Right), &mut tx), TreeKey::Handled);
    assert_eq!(nested.cursor(), Some("leaf"));
    assert!(nested.set_disabled("mid", true));
    assert_eq!(nested.handle_key_with_default_labels(&key(Key::Left), &mut tx), TreeKey::Handled);
    assert_eq!(nested.cursor(), Some("gp"));
}

#[test]
fn expand_to_and_reveal_preserve_visible_version_when_unchanged() {
    let mut st = TreeState::new();
    for (parent, id, branch) in [
        (None, "a", true),
        (Some("a"), "b", true),
        (Some("b"), "c", false),
        (Some("b"), "d", false),
        (None, "e", false),
    ] {
        assert!(st.insert(parent, id.to_owned(), branch));
    }

    let v0 = st.visible_version();
    st.expand_to("c");
    assert!(st.is_expanded("a") && st.is_expanded("b"));
    assert_eq!(st.visible_row("c"), Some(2));
    let v1 = st.visible_version();
    assert_ne!(v1, v0);

    // Sibling under already-open ancestors, root leaf, and missing key keep the cached version.
    st.expand_to("d");
    assert_eq!(st.visible_version(), v1);
    assert_eq!(st.visible_row("d"), Some(3));
    st.expand_to("e");
    st.expand_to("missing");
    assert_eq!(st.visible_version(), v1);

    // `reveal` keeps the version when already visible, and rebuilds after collapsing an ancestor.
    let mut tx = Tx::default();
    assert!(st.reveal("d", &mut tx));
    assert_eq!(st.cursor(), Some("d"));
    assert_eq!(st.visible_version(), v1);
    assert!(!st.reveal("missing", &mut tx));
    assert_eq!(st.visible_version(), v1);

    // Collapse grandparent while keeping inner parent open so `expand_to` must not stop early.
    st.set_expanded("a", false);
    assert_eq!(st.visible_row("c"), None);
    let v2 = st.visible_version();
    assert_ne!(v2, v1);
    assert!(st.reveal("c", &mut tx));
    assert!(st.is_expanded("a") && st.is_expanded("b"));
    assert_eq!(st.visible_row("c"), Some(2));
    let v3 = st.visible_version();
    assert_ne!(v3, v2);

    // No-op `set_expanded` and `expand_all` keep `visible_version`; re-closing still hoists.
    st.set_expanded("a", true);
    st.expand_all();
    assert_eq!(st.visible_version(), v3);
    st.set_expanded("b", false);
    let v4 = st.visible_version();
    assert_ne!(v4, v3);
    st.select("c");
    st.set_expanded("b", false);
    assert_eq!(st.cursor(), Some("b"));
    assert_eq!(st.visible_version(), v4);

    // A no-op `expand_to` does not clear or mask a pending rebuild left by an earlier mutation.
    st.expand_to("c");
    let v5 = st.visible_version();
    assert!(st.insert(Some("b"), "f".into(), false));
    assert!(st.visible.borrow().dirty);
    st.expand_to("f");
    assert!(st.visible.borrow().dirty);
    assert_ne!(st.visible_version(), v5);
    assert_eq!(st.visible_row("f"), Some(4));
}

#[test]
fn filtered_expand_to_skips_rebuild_when_visible_and_persists_open_state() {
    let mut st = TreeState::new();
    for (parent, id, branch) in [
        (None, "a", true),
        (Some("a"), "b", true),
        (Some("b"), "c", false),
        (Some("b"), "d", false),
        (None, "e", false),
    ] {
        assert!(st.insert(parent, id.to_owned(), branch));
    }

    // Filter to `c` and `e` while underlying `a`/`b` start closed.
    let ids = ["a", "b", "c", "d", "e"];
    st.filter(&|i| matches!(ids[i], "c" | "e"));
    assert_eq!(st.visible_row("c"), Some(2));
    assert_eq!(st.visible_row("d"), None);
    assert!(!st.nodes[0].open && !st.nodes[1].open);
    let v0 = st.visible_version();

    // Already-visible filtered leaf and root keep the version while persisting `node.open`.
    st.expand_to("c");
    st.expand_to("e");
    assert_eq!(st.visible_version(), v0);
    assert!(st.nodes[0].open && st.nodes[1].open);

    // Expanding to a filtered-out leaf exposes it and bumps the version once.
    st.expand_to("d");
    assert_eq!(st.visible_row("d"), Some(3));
    let v1 = st.visible_version();
    assert_ne!(v1, v0);
    st.expand_to("d");
    assert_eq!(st.visible_version(), v1);

    // Re-opening a branch collapsed inside the filter bumps the version once.
    st.set_expanded("a", false);
    assert_eq!(st.visible_row("d"), None);
    let v2 = st.visible_version();
    assert_ne!(v2, v1);
    st.expand_to("d");
    assert_eq!(st.visible_row("d"), Some(3));
    let v3 = st.visible_version();
    assert_ne!(v3, v2);
    st.expand_to("d");
    assert_eq!(st.visible_version(), v3);

    // Clearing the filter keeps the persisted ancestor expansion for `c` and `d`.
    st.clear_filter();
    assert!(st.is_expanded("a") && st.is_expanded("b"));
    assert_eq!(st.visible_row("c"), Some(2));
    assert_eq!(st.visible_row("d"), Some(3));
}

#[test]
fn tree_state_is_send_and_shares_node_id_allocations() {
    fn assert_send<T: Send>() {}
    assert_send::<TreeState>();

    let mut st = TreeState::with_capacity(2);
    assert!(st.insert(None, "src".to_owned(), true));
    let child = st.insert_under_index(Some(0), "src/lib.rs", false, 0).unwrap();
    assert_eq!(child, 1);
    for (idx, id) in [(0usize, "src"), (1usize, "src/lib.rs")] {
        let (key, &mapped) = st.index.get_key_value(id).unwrap();
        assert_eq!(mapped, idx);
        assert!(Arc::ptr_eq(&st.nodes[idx].id, key));
        assert_eq!(Arc::strong_count(&st.nodes[idx].id), 2);
    }
}

fn assert_visible_bijection(st: &TreeState) {
    let vis = st.rows();
    assert_eq!(vis.row_of.len(), st.nodes.len());
    let mut seen = vec![false; st.nodes.len()];
    for (row, &node) in vis.rows.iter().enumerate() {
        assert_eq!(vis.row_of[node], row);
        assert!(!seen[node]);
        seen[node] = true;
    }
    for (node, &was_seen) in seen.iter().enumerate() {
        if !was_seen {
            assert_eq!(vis.row_of[node], usize::MAX);
        }
    }
}

#[test]
fn visible_cache_reuses_buffers_and_clears_stale_entries() {
    let mut st = TreeState::with_capacity(43);
    let a = st.insert_under_index(None, "a", true, 20).unwrap();
    for i in 0..20 {
        assert!(st.insert_under_index(Some(a), &format!("a_{i:02}"), false, 0).is_some());
    }
    let b = st.insert_under_index(None, "b", true, 20).unwrap();
    for i in 0..20 {
        assert!(st.insert_under_index(Some(b), &format!("b_{i:02}"), false, 0).is_some());
    }
    assert!(st.insert_under_index(None, "z", false, 0).is_some());
    st.expand_all();
    assert_eq!(st.visible_len(), 43);
    assert_visible_bijection(&st);

    let snap = {
        let v = st.visible.borrow();
        (v.rows.as_ptr(), v.rows.capacity(), v.row_of.as_ptr(), v.row_of.capacity(), v.stack.as_ptr(), v.stack.capacity())
    };
    st.toggle("a");
    assert_eq!(st.visible_len(), 23);
    assert_visible_bijection(&st);
    assert_eq!(st.visible_row("a_00"), None);
    assert_eq!(st.visible_row("b"), Some(1));
    assert_eq!(st.visible_row("z"), Some(22));
    st.toggle("a");
    assert_eq!(st.visible_len(), 43);
    assert_visible_bijection(&st);
    let after_toggle = {
        let v = st.visible.borrow();
        (v.rows.as_ptr(), v.rows.capacity(), v.row_of.as_ptr(), v.row_of.capacity(), v.stack.as_ptr(), v.stack.capacity())
    };
    assert_eq!(after_toggle, snap);

    let ids: Vec<String> = (0..st.len()).map(|i| st.id_of(i).to_owned()).collect();
    st.sort_by(&mut |x, y| ids[y].cmp(&ids[x]));
    assert_visible_bijection(&st);
    assert_eq!(st.visible_id(0), Some("z"));

    st.filter(&|i| ids[i] == "b_05");
    assert_eq!(st.visible_len(), 2);
    assert_visible_bijection(&st);
    st.clear_filter();
    assert_eq!(st.visible_len(), 43);
    assert_visible_bijection(&st);
    let after_ops = {
        let v = st.visible.borrow();
        (v.rows.as_ptr(), v.rows.capacity(), v.row_of.as_ptr(), v.row_of.capacity(), v.stack.as_ptr(), v.stack.capacity())
    };
    assert_eq!(after_ops, snap);

    // `select_range`, `move_to(..., true)`, and `SelectAll` borrow the cached visible list directly.
    st.set_multi(true);
    assert!(st.set_disabled("b_18", true));
    st.select("z");
    st.select_range("b_17");
    assert_eq!(st.selected().collect::<Vec<_>>(), ["z", "b", "b_19", "b_17"]);
    let mut tx = Tx::default();
    let down_shift = KeyEvent { key: Key::Down, mods: Mods { shift: true, ..Mods::NONE } };
    assert_eq!(st.handle_key_with_default_labels(&down_shift, &mut tx), TreeKey::Handled);
    assert!(st.is_selected("b_16"));
    let cmd_a = KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::NONE } };
    assert_eq!(st.handle_key_with_default_labels(&cmd_a, &mut tx), TreeKey::Handled);
    assert_eq!(st.selected().count(), 42);
    assert!(!st.is_selected("b_18"));

    // Shrinking `nodes` truncates `row_of` without indexing out of bounds or leaving stale rows.
    st.nodes.truncate(1);
    st.nodes[0].children.clear();
    st.roots.retain(|&idx| idx == 0);
    st.index.retain(|_, idx| *idx == 0);
    st.dirty();
    assert_eq!(st.visible_len(), 1);
    assert_visible_bijection(&st);
    assert_eq!(st.visible.borrow().row_of, [0]);

    let v_before_clear = st.visible_version();
    st.clear();
    {
        let v = st.visible.borrow();
        assert!(v.dirty);
        assert_eq!((v.rows.capacity(), v.row_of.capacity(), v.stack.capacity()), (0, 0, 0));
    }
    assert_ne!(st.visible_version(), v_before_clear);
    assert_eq!(st.visible_len(), 0);
}

#[test]
fn with_capacity_insert_under_index_and_row_is_branch_parity() {
    let mut by_id = TreeState::new();
    let mut by_idx = TreeState::with_capacity(5);
    assert!(by_idx.nodes.capacity() >= 5 && by_idx.index.capacity() >= 5);

    assert!(by_id.insert(None, "empty".into(), true));
    assert_eq!(by_idx.insert_under_index(None, "empty", true, 0), Some(0));

    assert!(by_id.insert(None, "src".into(), true));
    let src = by_idx.insert_under_index(None, "src", true, 2).unwrap();
    assert_eq!(src, 1);
    assert!(by_idx.nodes[src].children.capacity() >= 2);

    for leaf in ["src/a.rs", "src/b.rs"] {
        assert!(by_id.insert(Some("src"), leaf.into(), false));
        assert!(by_idx.insert_under_index(Some(src), leaf, false, 0).is_some());
    }
    assert!(by_id.insert(None, "README.md".into(), false));
    assert!(by_idx.insert_under_index(None, "README.md", false, 0).is_some());

    // Duplicate IDs and out-of-range parent indices return `None` without mutating state.
    assert_eq!(by_idx.visible_len(), 3);
    assert!(!by_idx.visible.borrow().dirty);
    assert_eq!(by_idx.insert_under_index(None, "src", true, 0), None);
    assert_eq!(by_idx.insert_under_index(Some(src), "src/a.rs", false, 0), None);
    assert_eq!(by_idx.insert_under_index(Some(99), "orphan", false, 0), None);
    assert_eq!(by_idx.len(), 5);
    assert!(!by_idx.contains("orphan"));
    assert_eq!(by_idx.children(Some("src")).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
    assert!(!by_idx.visible.borrow().dirty);

    by_id.expand_all();
    by_idx.expand_all();
    assert_eq!(by_id.visible_len(), by_idx.visible_len());
    for r in 0..by_id.visible_len() {
        let (ni_a, row_a) = by_id.row(r).unwrap();
        let (ni_b, row_b) = by_idx.row(r).unwrap();
        assert_eq!((ni_a, row_a), (ni_b, row_b));
        assert_eq!(row_b.is_branch(), by_idx.is_branch(row_b.id));
    }

    // Under a filter, a matched branch with no shown children has `expanded == None` yet `is_branch() == true`.
    let ids = ["empty", "src", "src/a.rs", "src/b.rs", "README.md"];
    by_idx.filter(&|i| matches!(ids[i], "src" | "README.md"));
    let (_, src_row) = by_idx.row(0).unwrap();
    let (_, readme_row) = by_idx.row(1).unwrap();
    assert_eq!((src_row.id, src_row.expanded, src_row.is_branch()), ("src", None, true));
    assert_eq!((readme_row.id, readme_row.is_branch()), ("README.md", false));
    assert!(!TreeRow::new("x", 0).is_branch());
    assert!(TreeRow::new("x", 0).expanded(Some(false)).is_branch());
}

#[test]
fn selection_generation_clears_in_o1_and_handles_rollover() {
    let mut st = TreeState::new();
    assert!(st.insert(None, "a".into(), false));
    assert!(st.insert(None, "b".into(), false));
    assert!(st.insert(None, "c".into(), false));
    st.select("a");
    assert!(st.is_selected("a"));
    // Leave a stale stamp of 1 on "a", jump to u32::MAX, select "b", then clear to force rollover.
    st.sel_gen = u32::MAX;
    st.nodes[0].selected_gen = 1;
    st.nodes[1].selected_gen = u32::MAX;
    assert!(st.is_selected("b") && !st.is_selected("a"));
    st.clear_selection();
    assert_eq!(st.sel_gen, 1);
    assert!(!st.is_selected("a") && !st.is_selected("b") && !st.is_selected("c"));
    st.select("c");
    assert!(st.is_selected("c") && !st.is_selected("a") && !st.is_selected("b"));
}
