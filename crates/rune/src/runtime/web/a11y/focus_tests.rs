//! Tests for web focus proxy semantic container projection (`co`, `cl`, `cms`, `cor`, `crc`,
//! `ccc`, `rri`) and non-virtual / levelled ordered-set `[pos, size]` fallback.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::{Value, json};

use crate::runtime::web_a11y::A11yMirror;
use crate::{Cx, El, Env, GrowthSpec, Orientation, Runtime, ScrollSpec, col, el, row, text};

fn focus_of<S: 'static>(rt: &mut Runtime<S>, mirror: &mut A11yMirror, key: &str) -> Value {
    let key = key.to_owned();
    rt.update(move |_, tx| tx.focus(key, true));
    rt.frame(0.0);
    rune_json::parse_owned(rt.core().web_a11y_focus(mirror).expect("focus proxy json"))
        .expect("valid focus json")
}

#[test]
fn web_focus_proxy_projects_container_roles_and_attributes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .gap(4.0)
            .child(
                col()
                    .key("inbox")
                    .role("list")
                    .label("Inbox")
                    .child(row().key("li-0").role("listitem").label("First").focusable(true).size(120.0, 24.0))
                    .child(row().key("li-1").role("listitem").label("Second").focusable(true).size(120.0, 24.0)),
            )
            .child(
                col()
                    .key("fruits")
                    .role("listbox")
                    .label("Fruits")
                    .multiselectable(true)
                    .orientation(Orientation::Vertical)
                    .child(row().key("opt-0").role("option").label("Apple").focusable(true).size(120.0, 24.0))
                    .child(row().key("opt-1").role("option").label("Banana").focusable(true).size(120.0, 24.0)),
            )
            .child(
                row()
                    .key("tabs")
                    .role("tablist")
                    .label("Sections")
                    .orientation(Orientation::Horizontal)
                    .child(el().key("tab-0").role("tab").label("Code").focusable(true).size(80.0, 24.0))
                    .child(el().key("tab-1").role("tab").label("Issues").focusable(true).size(80.0, 24.0)),
            )
            .child(
                col()
                    .key("file-menu")
                    .role("menu")
                    .label("File")
                    .child(el().key("mi-0").role("menuitem").label("New").focusable(true).size(100.0, 24.0))
                    .child(el().key("mi-1").role("menuitemcheckbox").label("Wrap").focusable(true).size(100.0, 24.0))
                    .child(el().key("mi-2").role("menuitemradio").label("Spaces").focusable(true).size(100.0, 24.0)),
            )
            .child(
                row()
                    .key("top-bar")
                    .role("menubar")
                    .label("Application")
                    .child(el().key("mb-0").role("menuitem").label("Edit").focusable(true).size(80.0, 24.0)),
            )
            .child(
                row()
                    .key("size-group")
                    .role("radiogroup")
                    .label("Size")
                    .orientation(Orientation::Horizontal)
                    .child(el().key("rad-0").role("radio").label("Small").focusable(true).size(60.0, 24.0))
                    .child(el().key("rad-1").role("radio").label("Large").focusable(true).size(60.0, 24.0)),
            )
            .child(
                col()
                    .key("news")
                    .role("feed")
                    .label("Updates")
                    .child(el().key("art-0").role("article").label("Release 1").focusable(true).size(160.0, 24.0))
                    .child(el().key("art-1").role("article").label("Release 2").focusable(true).size(160.0, 24.0)),
            )
            .child(
                col()
                    .key("sheet")
                    .role("grid")
                    .label("Budget")
                    .multiselectable(true)
                    .row_count(12)
                    .column_count(4)
                    .child(
                        row()
                            .key("grid-r1")
                            .role("row")
                            .row_index(2)
                            .focusable(true)
                            .size(200.0, 24.0)
                            .child(
                                el().key("cell-a")
                                    .role("gridcell")
                                    .label("Q1")
                                    .column_index(1)
                                    .focusable(true)
                                    .size(80.0, 24.0),
                            )
                            .child(
                                el().key("grid-plain-cell")
                                    .role("cell")
                                    .label("Q2")
                                    .column_index(2)
                                    .focusable(true)
                                    .size(80.0, 24.0),
                            )
                            .child(
                                el().key("col-hdr")
                                    .role("columnheader")
                                    .label("Amount")
                                    .column_index(3)
                                    .focusable(true)
                                    .size(80.0, 24.0),
                            ),
                    ),
            )
            .child(
                col()
                    .key("tbl")
                    .role("table")
                    .label("Summary")
                    .row_count(5)
                    .column_count(3)
                    .child(
                        row()
                            .key("tbl-r1")
                            .role("row")
                            .row_index(3)
                            .child(
                                el().key("tbl-cell")
                                    .role("cell")
                                    .label("Total")
                                    .focusable(true)
                                    .size(80.0, 24.0),
                            )
                            .child(
                                el().key("row-hdr")
                                    .role("rowheader")
                                    .label("EMEA")
                                    .focusable(true)
                                    .size(80.0, 24.0),
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    let li = focus_of(&mut rt, &mut mirror, "li-0");
    assert_eq!(li["o"], json!("listitem"));
    assert_eq!(li["co"], json!("list"));
    assert_eq!(li["cl"], json!("Inbox"));
    assert_eq!(li["n"], json!([1, 2]));

    let opt = focus_of(&mut rt, &mut mirror, "opt-1");
    assert_eq!(opt["o"], json!("option"));
    assert_eq!(opt["co"], json!("listbox"));
    assert_eq!(opt["cl"], json!("Fruits"));
    assert_eq!(opt["cms"], json!(true));
    assert_eq!(opt["cor"], json!("vertical"));
    assert_eq!(opt["n"], json!([2, 2]));

    let tab = focus_of(&mut rt, &mut mirror, "tab-0");
    assert_eq!(tab["o"], json!("tab"));
    assert_eq!(tab["co"], json!("tablist"));
    assert_eq!(tab["cl"], json!("Sections"));
    assert_eq!(tab["cor"], json!("horizontal"));
    assert_eq!(tab["n"], json!([1, 2]));

    // Mixed menuitem / menuitemcheckbox / menuitemradio count together inside `menu`.
    let mi = focus_of(&mut rt, &mut mirror, "mi-1");
    assert_eq!(mi["o"], json!("menuitemcheckbox"));
    assert_eq!(mi["co"], json!("menu"));
    assert_eq!(mi["cl"], json!("File"));
    assert_eq!(mi["n"], json!([2, 3]));

    let mb = focus_of(&mut rt, &mut mirror, "mb-0");
    assert_eq!(mb["o"], json!("menuitem"));
    assert_eq!(mb["co"], json!("menubar"));
    assert_eq!(mb["cl"], json!("Application"));
    assert_eq!(mb["n"], json!([1, 1]));

    let rad = focus_of(&mut rt, &mut mirror, "rad-1");
    assert_eq!(rad["o"], json!("radio"));
    assert_eq!(rad["co"], json!("radiogroup"));
    assert_eq!(rad["cl"], json!("Size"));
    assert_eq!(rad["cor"], json!("horizontal"));
    assert_eq!(rad["n"], json!([2, 2]));

    let art = focus_of(&mut rt, &mut mirror, "art-1");
    assert_eq!(art["o"], json!("article"));
    assert_eq!(art["co"], json!("feed"));
    assert_eq!(art["cl"], json!("Updates"));
    assert_eq!(art["n"], json!([2, 2]));

    let grid_row = focus_of(&mut rt, &mut mirror, "grid-r1");
    assert_eq!(grid_row["o"], json!("row"));
    assert_eq!(grid_row["co"], json!("grid"));
    assert_eq!(grid_row["cl"], json!("Budget"));
    assert_eq!(grid_row["cms"], json!(true));
    assert_eq!(grid_row["crc"], json!(12));
    assert_eq!(grid_row["ccc"], json!(4));
    assert_eq!(grid_row.get("n"), None, "plain grid rows are not ordered-set items");

    let cell = focus_of(&mut rt, &mut mirror, "cell-a");
    assert_eq!(cell["o"], json!("gridcell"));
    assert_eq!(cell["co"], json!("grid"));
    assert_eq!(cell["cl"], json!("Budget"));
    assert_eq!(cell["crc"], json!(12));
    assert_eq!(cell["ccc"], json!(4));
    assert_eq!(cell["rri"], json!(2));
    assert_eq!(cell["ci"], json!(1));
    assert_eq!(cell.get("n"), None);

    let grid_plain_cell = focus_of(&mut rt, &mut mirror, "grid-plain-cell");
    assert_eq!(grid_plain_cell["o"], json!("gridcell"));
    assert_eq!(grid_plain_cell["co"], json!("grid"));
    assert_eq!(grid_plain_cell["rri"], json!(2));

    let col_hdr = focus_of(&mut rt, &mut mirror, "col-hdr");
    assert_eq!(col_hdr["o"], json!("columnheader"));
    assert_eq!(col_hdr["co"], json!("grid"));
    assert_eq!(col_hdr["rri"], json!(2));

    let tbl_cell = focus_of(&mut rt, &mut mirror, "tbl-cell");
    assert_eq!(tbl_cell["o"], json!("cell"));
    assert_eq!(tbl_cell["co"], json!("table"));
    assert_eq!(tbl_cell["cl"], json!("Summary"));
    assert_eq!(tbl_cell["crc"], json!(5));
    assert_eq!(tbl_cell["ccc"], json!(3));
    assert_eq!(tbl_cell["rri"], json!(3));

    let row_hdr = focus_of(&mut rt, &mut mirror, "row-hdr");
    assert_eq!(row_hdr["o"], json!("rowheader"));
    assert_eq!(row_hdr["co"], json!("table"));
    assert_eq!(row_hdr["rri"], json!(3));
}

#[test]
fn web_focus_proxy_counts_live_non_virtual_peers_and_levelled_tree_branches() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .gap(4.0)
            // Non-virtual list with hidden, inert, zero-opacity, non-item heading, and nested sublist.
            .child(
                col()
                    .key("tasks")
                    .role("list")
                    .label("Tasks")
                    .child(text("Header").key("list-hdr").role("heading").level(2))
                    .child(
                        col()
                            .key("t0")
                            .role("listitem")
                            .label("Alpha")
                            .focusable(true)
                            .size(160.0, 24.0)
                            .child(
                                col()
                                    .key("sub-list")
                                    .role("list")
                                    .label("Subtasks")
                                    .child(el().key("sub-0").role("listitem").label("Sub A").focusable(true).size(120.0, 20.0))
                                    .child(el().key("sub-1").role("listitem").label("Sub B").focusable(true).size(120.0, 20.0)),
                            ),
                    )
                    .child(el().key("t-hidden").role("listitem").label("Hidden").a11y_hidden().size(120.0, 20.0))
                    .child(el().key("t-inert").role("listitem").label("Inert").inert().size(120.0, 20.0))
                    .child(el().key("t-zero").role("listitem").label("Invisible").opacity(0.0).size(120.0, 20.0))
                    .child(el().key("t1").role("listitem").label("Beta").focusable(true).size(160.0, 24.0))
                    .child(el().key("t2").role("listitem").label("Gamma").focusable(true).size(160.0, 24.0)),
            )
            // Flat levelled tree: 2 level-1 roots; first root has 2 level-2 children (first has a level-3 child);
            // second root has 1 level-2 child plus a hidden level-2 sibling.
            .child(
                col()
                    .key("explorer")
                    .role("tree")
                    .label("Files")
                    .child(el().key("src").role("treeitem").label("src").level(1).focusable(true).size(120.0, 20.0))
                    .child(el().key("mod-a").role("treeitem").label("a.rs").level(2).focusable(true).size(120.0, 20.0))
                    .child(el().key("mod-a1").role("treeitem").label("a1.rs").level(3).focusable(true).size(120.0, 20.0))
                    .child(el().key("mod-b").role("treeitem").label("b.rs").level(2).focusable(true).size(120.0, 20.0))
                    .child(el().key("docs").role("treeitem").label("docs").level(1).focusable(true).size(120.0, 20.0))
                    .child(el().key("doc-hid").role("treeitem").label("draft.md").level(2).a11y_hidden().size(120.0, 20.0))
                    .child(el().key("doc-0").role("treeitem").label("guide.md").level(2).focusable(true).size(120.0, 20.0)),
            )
            // Unlevelled tree with keyed layout wrappers (`col().key(...)`) vs intentional semantic
            // `role("group")` branch: keyed wrappers must not fragment peers into 1 of 1.
            .child(
                col()
                    .key("keyed-tree")
                    .role("tree")
                    .label("Project")
                    .child(
                        col()
                            .key("wrap-0")
                            .child(el().key("kt-0").role("treeitem").label("Cargo.toml").focusable(true).size(120.0, 20.0)),
                    )
                    .child(
                        col()
                            .key("wrap-1")
                            .child(el().key("kt-1").role("treeitem").label("src").focusable(true).size(120.0, 20.0)),
                    )
                    .child(
                        col()
                            .key("src-branch")
                            .role("group")
                            .child(
                                col()
                                    .key("sub-wrap-0")
                                    .child(el().key("kt-sub-0").role("treeitem").label("main.rs").focusable(true).size(120.0, 20.0)),
                            )
                            .child(
                                col()
                                    .key("sub-wrap-1")
                                    .child(el().key("kt-sub-1").role("treeitem").label("lib.rs").focusable(true).size(120.0, 20.0)),
                            ),
                    )
                    .child(
                        col()
                            .key("wrap-2")
                            .child(el().key("kt-2").role("treeitem").label("README.md").focusable(true).size(120.0, 20.0)),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    // Outer list has 3 live items (Alpha, Beta, Gamma); hidden/inert/zero/heading/sublist excluded.
    let t0 = focus_of(&mut rt, &mut mirror, "t0");
    assert_eq!((t0["co"].as_str(), t0["cl"].as_str(), &t0["n"]), (Some("list"), Some("Tasks"), &json!([1, 3])));
    let t2 = focus_of(&mut rt, &mut mirror, "t2");
    assert_eq!((t2["co"].as_str(), &t2["n"]), (Some("list"), &json!([3, 3])));

    // Nested sublist counts only its own 2 items and uses its own label.
    let sub1 = focus_of(&mut rt, &mut mirror, "sub-1");
    assert_eq!((sub1["co"].as_str(), sub1["cl"].as_str(), &sub1["n"]), (Some("list"), Some("Subtasks"), &json!([2, 2])));

    // Flat levelled tree: level 1 has 2 roots (src, docs).
    let src = focus_of(&mut rt, &mut mirror, "src");
    assert_eq!((src["co"].as_str(), src["cl"].as_str(), &src["l"], &src["n"]), (Some("tree"), Some("Files"), &json!(1), &json!([1, 2])));
    let docs = focus_of(&mut rt, &mut mirror, "docs");
    assert_eq!((&docs["l"], &docs["n"]), (&json!(1), &json!([2, 2])));

    // Level 2 under `src`: a.rs (1 of 2) and b.rs (2 of 2), skipping deeper level 3 a1.rs.
    let mod_a = focus_of(&mut rt, &mut mirror, "mod-a");
    assert_eq!((&mod_a["l"], &mod_a["n"]), (&json!(2), &json!([1, 2])));
    let mod_b = focus_of(&mut rt, &mut mirror, "mod-b");
    assert_eq!((&mod_b["l"], &mod_b["n"]), (&json!(2), &json!([2, 2])));

    // Level 3 under `a.rs`: 1 of 1.
    let mod_a1 = focus_of(&mut rt, &mut mirror, "mod-a1");
    assert_eq!((&mod_a1["l"], &mod_a1["n"]), (&json!(3), &json!([1, 1])));

    // Level 2 under `docs`: 1 of 1 (hidden sibling excluded, earlier `src` branch excluded).
    let doc0 = focus_of(&mut rt, &mut mirror, "doc-0");
    assert_eq!((&doc0["l"], &doc0["n"]), (&json!(2), &json!([1, 1])));

    // Unlevelled tree with keyed layout wrappers counts all 3 root items together (excluding
    // items inside the explicit semantic `role("group")` branch).
    let kt0 = focus_of(&mut rt, &mut mirror, "kt-0");
    assert_eq!((kt0["co"].as_str(), kt0["cl"].as_str(), &kt0["n"]), (Some("tree"), Some("Project"), &json!([1, 3])));
    let kt2 = focus_of(&mut rt, &mut mirror, "kt-2");
    assert_eq!((kt2["co"].as_str(), &kt2["n"]), (Some("tree"), &json!([3, 3])));

    // Items inside the explicit semantic `role("group")` branch count within that branch (even
    // when individually wrapped in keyed layout containers).
    let kt_sub0 = focus_of(&mut rt, &mut mirror, "kt-sub-0");
    assert_eq!((kt_sub0["co"].as_str(), &kt_sub0["n"]), (Some("tree"), &json!([1, 2])));
    let kt_sub1 = focus_of(&mut rt, &mut mirror, "kt-sub-1");
    assert_eq!((kt_sub1["co"].as_str(), &kt_sub1["n"]), (Some("tree"), &json!([2, 2])));
}

#[test]
fn web_focus_proxy_preserves_virtual_and_explicit_set_pos_and_omits_standalone_containers() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .gap(4.0)
            // Virtual listbox with 40 total items (only viewport slice mounted): must report [1, 40].
            .child(
                col()
                    .size(300.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("vlist")
                            .role("listbox")
                            .label("Virtual Options")
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                40,
                                30.0,
                                |_: &(), i| format!("vopt-{i}").into(),
                                |_: &(), i| {
                                    let item = row()
                                        .role("option")
                                        .label(format!("Option {i}"))
                                        .focusable(true)
                                        .h(30.0);
                                    if i == 1 { item.position_in_set(7, 99) } else { item }
                                },
                            ),
                    ),
            )
            // Standalone controls & button inside a list item must omit container fields.
            .child(
                col()
                    .key("outer-list")
                    .role("list")
                    .label("Outer")
                    .child(
                        row()
                            .key("row-with-btn")
                            .role("listitem")
                            .label("Row")
                            .child(
                                el().key("inner-btn")
                                    .role("button")
                                    .label("Delete")
                                    .focusable(true)
                                    .on_press(|_: &mut ()| {})
                                    .size(80.0, 24.0),
                            ),
                    ),
            )
            .child(
                el().key("standalone-btn")
                    .role("button")
                    .label("Save")
                    .focusable(true)
                    .on_press(|_: &mut ()| {})
                    .size(80.0, 24.0),
            )
            .child(
                el().key("standalone-article")
                    .role("article")
                    .label("Post")
                    .focusable(true)
                    .size(120.0, 24.0),
            )
            .child(
                el().key("orphan-li")
                    .role("listitem")
                    .label("Orphan")
                    .focusable(true)
                    .size(120.0, 24.0),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);
    let mut mirror = A11yMirror::default();

    // Virtual list reports total 40 (not just mounted slice), plus container role & label.
    let v0 = focus_of(&mut rt, &mut mirror, "vopt-0");
    assert_eq!(v0["o"], json!("option"));
    assert_eq!(v0["co"], json!("listbox"));
    assert_eq!(v0["cl"], json!("Virtual Options"));
    assert_eq!(v0["n"], json!([1, 40]));

    // Explicit `position_in_set` still wins over virtual and peer counts.
    let v1 = focus_of(&mut rt, &mut mirror, "vopt-1");
    assert_eq!(v1["n"], json!([7, 99]));

    // Standalone controls, standalone article, and button inside a listitem emit no container fields.
    for key in ["inner-btn", "standalone-btn", "standalone-article", "orphan-li"] {
        let f = focus_of(&mut rt, &mut mirror, key);
        for field in ["co", "cl", "cms", "cor", "crc", "ccc", "rri"] {
            assert_eq!(f.get(field), None, "{key} must not emit {field}: {f}");
        }
    }
}

#[test]
fn web_focus_proxy_emits_css_bounds_across_controls_active_descendant_inline_links_zoom_and_scroll() {
    use crate::{Key, KeyEvent, Link, Mods, TextEdit, rich, text_input};

    struct State {
        zoom: f32,
        palette: TextEdit,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        col()
            .key("root")
            .size(480.0, 420.0)
            .child(
                el().key("save-btn")
                    .role("button")
                    .label("Save")
                    .focusable(true)
                    .on_press(|_: &mut State| {})
                    .absolute(20.0, 30.0)
                    .size(100.0, 32.0),
            )
            .child(
                text_input(&s.palette, crate::tok::type_::BODY)
                    .single_line()
                    .key("pal")
                    .label("Command")
                    .active_descendant("pal-opt")
                    .absolute(16.0, 80.0)
                    .size(200.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.palette),
            )
            .child(
                col()
                    .key("pal-list")
                    .role("listbox")
                    .label("Commands")
                    .absolute(16.0, 120.0)
                    .size(200.0, 60.0)
                    .child(
                        el().key("pal-opt")
                            .role("option")
                            .label("Run")
                            .size(160.0, 24.0),
                    ),
            )
            .child(
                rich("Open Local app and Docs", vec![])
                    .key("para")
                    .font(crate::tok::type_::BODY)
                    .absolute(16.0, 196.0)
                    .size(320.0, 28.0)
                    .link(Link::new(5..14, "https://example.com/local"))
                    .link(Link::new(19..23, "https://example.com/docs"))
                    .on_link(|_: &mut State, _, _| {}),
            )
            .child(
                col()
                    .key("scroller")
                    .absolute(16.0, 240.0)
                    .size(300.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .child(el().size(280.0, 40.0))
                    .child(
                        el().key("scroll-btn")
                            .role("button")
                            .label("Scrolled Action")
                            .focusable(true)
                            .on_press(|_: &mut State| {})
                            .size(120.0, 28.0),
                    )
                    .child(el().size(280.0, 260.0)),
            )
    }

    let mut rt = Runtime::new(
        State { zoom: 1.0, palette: TextEdit::default() },
        view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    // 1. Standard button emits exact CSS-pixel [x, y, w, h] bounds.
    let btn = focus_of(&mut rt, &mut mirror, "save-btn");
    assert_eq!(btn["o"], json!("button"));
    assert_eq!(btn["r"], json!([20.0, 30.0, 100.0, 32.0]));
    assert!(rt.core().web_a11y_focus(&mut mirror).is_none(), "idle frame emits no duplicate focus update");

    // 2. El::active_descendant emits the highlighted option row's bounds, not the host text input's.
    let pal = focus_of(&mut rt, &mut mirror, "pal");
    assert_eq!(pal["o"], json!("option"));
    assert_eq!(pal["f"], json!("Command"));
    assert_eq!(pal["r"], json!([16.0, 120.0, 160.0, 24.0]));

    // 3. Inline links emit the union of link_boxes_for for the focused link, distinct per link.
    let para_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("para")).unwrap();
    rt.update(|_, tx| tx.focus("pal", true));
    rt.frame(0.0);
    let _ = rt.core().web_a11y_focus(&mut mirror);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let link0: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("focus proxy for inline link 0"),
    ).unwrap();
    assert_eq!(link0["o"], json!("link"));
    assert_eq!(link0["t"], json!("Local app"));
    let r0: [f64; 4] = std::array::from_fn(|i| link0["r"][i].as_f64().expect("link 0 rect"));
    assert!(r0[2] > 0.0 && r0[2] < 320.0 && r0[3] > 0.0, "link 0 rect should be tighter than paragraph: {r0:?}");
    let expected_l0 = rt.core().link_boxes_for(para_idx, 0, rt.core().drawn_box(para_idx))
        .into_iter().map(|(_, b)| b)
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
        .expect("link 0 boxes");
    assert!((r0[0] - f64::from(expected_l0[0])).abs() <= 0.15, "link 0 x: {r0:?} vs {expected_l0:?}");
    assert!((r0[1] - f64::from(expected_l0[1])).abs() <= 0.15, "link 0 y: {r0:?} vs {expected_l0:?}");

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let link1: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("focus proxy for inline link 1"),
    ).unwrap();
    assert_eq!(link1["o"], json!("link"));
    assert_eq!(link1["t"], json!("Docs"));
    let r1: [f64; 4] = std::array::from_fn(|i| link1["r"][i].as_f64().expect("link 1 rect"));
    assert!(r1[0] > r0[0], "second inline link must sit to the right of first: {r0:?} vs {r1:?}");
    assert!(r1[2] > 0.0 && r1[3] > 0.0);

    // 4. UI zoom scales emitted CSS-pixel bounds for both controls and active-descendant rows.
    rt.update(|s, tx| {
        s.zoom = 1.5;
        tx.focus("save-btn", true);
    });
    rt.frame(0.0);
    let btn_zoomed: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("zoomed button focus"),
    ).unwrap();
    assert_eq!(btn_zoomed["r"], json!([30.0, 45.0, 150.0, 48.0]));

    let pal_zoomed = focus_of(&mut rt, &mut mirror, "pal");
    assert_eq!(pal_zoomed["r"], json!([24.0, 180.0, 240.0, 36.0]));

    // 5. Zero-commit scroll movement updates focus_at bounds without requiring a tree commit.
    rt.update(|s, tx| {
        s.zoom = 1.0;
        tx.focus("scroll-btn", true);
    });
    rt.frame(0.0);
    let before_scroll: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("scroll-btn initial focus"),
    ).unwrap();
    let r_before: [f64; 4] = std::array::from_fn(|i| before_scroll["r"][i].as_f64().expect("initial scroll-btn rect"));
    assert_eq!(r_before, [16.0, 280.0, 120.0, 28.0]);

    rt.set_wheel_glide(false);
    let commits_before = rt.core().commit.commits;
    rt.wheel(120.0, 280.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, commits_before, "wheel scroll must not commit tree");
    let after_scroll: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("zero-commit scroll must re-emit updated bounds"),
    ).unwrap();
    let r_after: [f64; 4] = std::array::from_fn(|i| after_scroll["r"][i].as_f64().expect("scrolled rect"));
    assert_eq!(r_after, [16.0, 240.0, 120.0, 28.0], "scrolling down by 40 px must shift focused button upward by 40 px");
    assert!(rt.core().web_a11y_focus(&mut mirror).is_none(), "idle frame after scroll emits no duplicate focus update");
}

#[test]
fn web_focus_proxy_emits_explicit_text_owner_stable_id_and_updates_on_retained_pose_and_live_offset() {
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
    use crate::{Color, GesturePhase, Live, TextEdit, WheelEvent, text_input};

    struct State {
        unlabeled: TextEdit,
        labeled: TextEdit,
        offset: Live<[f32; 2]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(480.0, 220.0)
            // Named non-editable tree with active_descendant -> must NOT emit "te" (owned by canvas).
            .child(
                col()
                    .key("nav-tree")
                    .role("tree")
                    .label("Workspace Files")
                    .focusable(true)
                    .active_descendant("tree-node-0")
                    .absolute(10.0, 10.0)
                    .size(180.0, 60.0)
                    .child(el().key("tree-node-0").role("treeitem").label("src").size(160.0, 24.0)),
            )
            // Unlabeled editable field with active_descendant -> MUST emit "te": true (owned by activeText).
            .child(
                text_input(&s.unlabeled, crate::tok::type_::BODY)
                    .single_line()
                    .key("unlabeled-combo")
                    .active_descendant("unlabeled-opt")
                    .absolute(10.0, 80.0)
                    .size(180.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.unlabeled),
            )
            .child(
                col()
                    .role("listbox")
                    .absolute(10.0, 112.0)
                    .size(180.0, 30.0)
                    .child(el().key("unlabeled-opt").role("option").label("First").size(160.0, 24.0)),
            )
            // Labeled editable combobox without active_descendant -> MUST emit "te": true.
            .child(
                text_input(&s.labeled, crate::tok::type_::BODY)
                    .single_line()
                    .key("labeled-combo")
                    .role("combobox")
                    .label("Fruit")
                    .absolute(210.0, 80.0)
                    .size(160.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.labeled),
            )
            // Two distinct buttons with identical role and label -> must emit distinct "id".
            .child(
                el().key("del-a")
                    .role("button")
                    .label("Delete")
                    .focusable(true)
                    .on_press(|_: &mut State| {})
                    .absolute(210.0, 10.0)
                    .size(80.0, 28.0),
            )
            .child(
                el().key("del-b")
                    .role("button")
                    .label("Delete")
                    .focusable(true)
                    .on_press(|_: &mut State| {})
                    .absolute(300.0, 10.0)
                    .size(80.0, 28.0),
            )
            // Focused button driven by zero-commit live_offset.
            .child(
                el().key("live-btn")
                    .role("button")
                    .label("Live")
                    .focusable(true)
                    .on_press(|_: &mut State| {})
                    .absolute(210.0, 130.0)
                    .size(80.0, 28.0)
                    .live_offset(&s.offset),
            )
    }

    let mut rt = Runtime::new(
        State {
            unlabeled: TextEdit::default(),
            labeled: TextEdit::default(),
            offset: Live::new([0.0, 0.0]),
        },
        view,
        (480.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    // 1. Named non-editable tree: emits host label "f" but omits "te" (canvas stays owner).
    let tree_f = focus_of(&mut rt, &mut mirror, "nav-tree");
    assert_eq!(tree_f["o"], json!("treeitem"));
    assert_eq!(tree_f["f"], json!("Workspace Files"));
    assert_eq!(tree_f.get("te"), None, "non-editable tree must not set text-owner flag: {tree_f}");

    // 2. Unlabeled editable field with active_descendant: emits "te": true even when "f" is empty.
    let unl_f = focus_of(&mut rt, &mut mirror, "unlabeled-combo");
    assert_eq!(unl_f["o"], json!("option"));
    assert_eq!(unl_f["f"], json!(""));
    assert_eq!(unl_f.get("te"), Some(&json!(true)), "unlabeled editable field must set te:true: {unl_f}");

    // 3. Editable combobox without active_descendant: emits "te": true.
    let combo_f = focus_of(&mut rt, &mut mirror, "labeled-combo");
    assert_eq!(combo_f["o"], json!("combobox"));
    assert_eq!(combo_f.get("te"), Some(&json!(true)), "editable combobox must set te:true: {combo_f}");

    // 4. Two identical "Delete" buttons emit distinct stable "id" values.
    let del_a = focus_of(&mut rt, &mut mirror, "del-a");
    let del_b = focus_of(&mut rt, &mut mirror, "del-b");
    assert_eq!((&del_a["o"], &del_a["t"]), (&del_b["o"], &del_b["t"]));
    assert!(del_a["id"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(del_b["id"].as_str().is_some_and(|s| !s.is_empty()));
    assert_ne!(del_a["id"], del_b["id"], "distinct identical buttons must have distinct focus ids");

    // 5. Zero-commit live_offset movement updates "r" while preserving stable "id".
    let live0 = focus_of(&mut rt, &mut mirror, "live-btn");
    assert_eq!(live0["r"], json!([210.0, 130.0, 80.0, 28.0]));
    let live_commits = rt.core().commit.commits;
    rt.state.offset.set([18.0, 24.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, live_commits, "live_offset must not commit tree");
    let live1: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("live_offset must emit updated focus bounds"),
    ).unwrap();
    assert_eq!(live1["id"], live0["id"], "moving same node preserves focus id");
    assert_eq!(live1["r"], json!([228.0, 154.0, 80.0, 28.0]));
    assert!(rt.core().web_a11y_focus(&mut mirror).is_none());

    // 6. PoseOnly retained-scroll frame updates web_a11y_focus bounds with zero commits.
    fn retained_view(_: &(), _: &mut Cx<()>) -> El {
        let retained_spec = RetainedLayerSpec::new(RetainedLayerId(42)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("ret-scroll")
                .absolute(10.0, 10.0)
                .size(220.0, 140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .retained_layer(retained_spec)
                .child(el().size(200.0, 48.0).fill(Color::BLACK))
                .child(
                    el().key("ret-btn")
                        .role("button")
                        .label("Retained")
                        .focusable(true)
                        .on_press(|_: &mut ()| {})
                        .size(120.0, 28.0)
                        .fill(Color::WHITE),
                )
                .child(el().size(200.0, 400.0).fill(Color::BLACK)),
        )
    }

    let mut pose_rt = Runtime::new((), retained_view, (240.0, 190.0), Env::new(true, 1.0));
    pose_rt.frame(0.0);
    pose_rt.update(|_, tx| tx.focus("ret-btn", true));
    pose_rt.frame(0.0);
    for _ in 0..16 {
        if !pose_rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let mut pose_mirror = A11yMirror::default();
    let ret0: Value = rune_json::parse_owned(
        pose_rt.core().web_a11y_focus(&mut pose_mirror).expect("initial retained focus"),
    ).unwrap();
    assert_eq!(ret0["r"], json!([10.0, 58.0, 120.0, 28.0]));
    let _ = pose_rt.present_arm_pose_headless([240, 190]).expect("arm retained pose layer");
    let pose_commits = pose_rt.core().commit.commits;
    pose_rt.wheel_event(
        WheelEvent::new(0.0, -32.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let _ = pose_rt.present_step_pose_headless([240, 190]).expect("step retained PoseOnly scroll");
    assert_eq!(pose_rt.core().commit.commits, pose_commits, "PoseOnly scroll must not commit tree");
    let ret1: Value = rune_json::parse_owned(
        pose_rt.core().web_a11y_focus(&mut pose_mirror).expect("PoseOnly scroll must emit updated focus bounds"),
    ).unwrap();
    assert_eq!(ret1["id"], ret0["id"], "PoseOnly scroll preserves focus id");
    assert_eq!(ret1["r"], json!([10.0, 26.0, 120.0, 28.0]));
    assert!(pose_rt.core().web_a11y_focus(&mut pose_mirror).is_none());
}

#[test]
fn web_focus_proxy_filters_modal_masked_active_descendant() {
    use crate::{TextEdit, text_input};

    struct State {
        target: &'static str,
        input: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(400.0, 300.0)
            .child(
                col()
                    .key("bg-list")
                    .role("listbox")
                    .label("Background")
                    .absolute(10.0, 10.0)
                    .size(200.0, 60.0)
                    .child(
                        el().key("bg-opt")
                            .role("option")
                            .label("Secret Background Option")
                            .size(160.0, 24.0),
                    ),
            )
            .child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Modal")
                    .absolute(20.0, 100.0)
                    .size(260.0, 140.0)
                    .modal(true, |_: &mut State| {})
                    .child(
                        text_input(&s.input, crate::tok::type_::BODY)
                            .single_line()
                            .key("dlg-input")
                            .label("Search")
                            .active_descendant(s.target)
                            .size(200.0, 28.0)
                            .on_edit(|s: &mut State| &mut s.input),
                    )
                    .child(
                        col()
                            .key("dlg-list")
                            .role("listbox")
                            .label("Results")
                            .size(200.0, 40.0)
                            .child(
                                el().key("dlg-opt")
                                    .role("option")
                                    .label("Visible Modal Option")
                                    .size(160.0, 24.0),
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State {
            target: "bg-opt",
            input: TextEdit::default(),
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();

    // Background option masked by the active modal must not leak through the focus proxy.
    let masked = focus_of(&mut rt, &mut mirror, "dlg-input");
    assert_eq!(masked["o"], json!("textbox"));
    assert_eq!(masked["t"], json!("Search"));
    assert!(
        masked.get("f").is_none(),
        "masked active_descendant must be filtered out: {masked}"
    );
    assert_eq!(masked["r"], json!([20.0, 100.0, 200.0, 28.0]));
    assert!(!masked.to_string().contains("Secret Background Option"));

    // Switching active_descendant to an option inside the modal still projects that option.
    rt.update(|s, _| s.target = "dlg-opt");
    rt.frame(0.0);
    let visible = rune_json::parse_owned(
        rt.core()
            .web_a11y_focus(&mut mirror)
            .expect("visible modal active_descendant must emit focus update"),
    )
    .expect("valid focus json");
    assert_eq!(visible["o"], json!("option"));
    assert_eq!(visible["t"], json!("Visible Modal Option"));
    assert_eq!(visible["f"], json!("Search"));

    // Pointing back at the masked background option falls back to the modal input again.
    rt.update(|s, _| s.target = "bg-opt");
    rt.frame(0.0);
    let masked_again = rune_json::parse_owned(
        rt.core()
            .web_a11y_focus(&mut mirror)
            .expect("returning to masked active_descendant must emit focus update"),
    )
    .expect("valid focus json");
    assert_eq!(masked_again["o"], json!("textbox"));
    assert_eq!(masked_again["t"], json!("Search"));
    assert!(masked_again.get("f").is_none());
}
