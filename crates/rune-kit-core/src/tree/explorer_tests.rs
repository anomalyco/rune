use rune::{
    Cx, DragItem, DragPayload, El, Env, Key, KeyEvent, Mods, PhysicalInput, PointerPress, Runtime, ScrollBars, col, el,
    row,
};

use crate::{Kit, root};
#[cfg(feature = "menu")]
use crate::{MenuItem, context_menu};

use super::*;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::NONE }
}

fn find_key<S>(rt: &Runtime<S>, k: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(k))
}

fn row_rect<S>(rt: &Runtime<S>, id: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "treeitem" && e.key.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("row {id:?} not found"))
        .rect
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn click<S>(rt: &mut Runtime<S>, x: f32, y: f32, t: f64) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(t);
}

fn right_click<S>(rt: &mut Runtime<S>, x: f32, y: f32, t: f64) {
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(t);
}

fn focused_key<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| !e.exiting && e.focused).and_then(|e| e.key)
}

fn file_label<D>(n: &FileNode<D>) -> &str {
    n.label()
}

// 1. Empty folders in FileTree + normalization + deduplication + file/dir collisions ----------

#[test]
fn file_tree_empty_dirs_build_entries_build_paths_and_collisions() {
    // `.dir` and `.dirs` with empty/slash-only/repeated-slash inputs, deduplication, and compaction.
    let mut m = FileTree::new()
        .dir("empty")
        .dir("//empty//")
        .dirs(["", "/", "///", "//deep//nested//leaf_dir//", "deep/nested/leaf_dir"])
        .build([("src/main.rs", 1u32), ("//README.md//", 2)]);
    m.expand_all();
    assert!(m.is_branch("empty") && m.get("empty").unwrap().dir);
    assert!(!m.has_children("empty"));
    assert_eq!(m.get("empty").unwrap().data, None);
    assert!(m.is_branch("deep/nested/leaf_dir"), "empty nested chain compacts by default");
    assert_eq!(m.get("deep/nested/leaf_dir").unwrap().name, "deep/nested/leaf_dir");
    assert!(m.get("README.md").is_some());
    assert!(m.get("").is_none() && m.get("/").is_none());

    // Compact folders off keeps every empty intermediate folder node.
    let mut uncompacted = FileTree::new()
        .compact_folders(false)
        .dir("//a//b//c//")
        .build(std::iter::empty::<(&str, ())>());
    uncompacted.expand_all();
    let ids: Vec<&str> = (0..uncompacted.visible_len()).map(|i| uncompacted.visible_id(i).unwrap()).collect();
    assert_eq!(ids, ["a", "a/b", "a/b/c"]);
    assert!(uncompacted.is_branch("a/b/c"));

    // `build_entries` mixes `Some(data)` files and `None` folders, preserving branch on collisions
    // in either input order (including when compacting merges the colliding folder's parent!).
    let mut mixed = FileTree::new().build_entries([
        ("dup", Some(10u32)),
        ("dup", None),
        ("compacted", Some(20)),
        ("compacted/sub", None),
        ("nested/dir", None),
        ("nested/dir", Some(30)),
        ("nested/file.rs", Some(40)),
        ("", None),
        ("/", Some(50)),
    ]);
    mixed.expand_all();
    assert!(mixed.is_branch("dup") && mixed.get("dup").unwrap().dir);
    assert!(mixed.is_branch("compacted/sub") && mixed.get("compacted").is_none(), "colliding file dropped before compacting");
    assert!(mixed.is_branch("nested/dir") && mixed.get("nested/dir").unwrap().dir);
    assert_eq!(mixed.get("nested/file.rs").unwrap().data, Some(40));

    // `build_paths` accepts `(path, is_dir)` pairs cleanly.
    let mut by_paths = FileTree::new().build_paths([
        ("empty_dir", true),
        ("src/lib.rs", false),
        ("src", true),
        ("docs/guide", true),
    ]);
    by_paths.expand_all();
    assert!(by_paths.is_branch("empty_dir") && by_paths.get("empty_dir").unwrap().dir);
    assert!(by_paths.is_branch("docs/guide") && by_paths.get("docs/guide").unwrap().dir);
    assert!(by_paths.is_branch("src") && !by_paths.is_branch("src/lib.rs"));
    assert_eq!(by_paths.get("src/lib.rs").unwrap().data, Some(()));
}

// 2. TreeSelectCause + open_on_click + multi-select -------------------------------------------

struct OpenApp {
    files: TreeModel<FileNode<()>>,
    open_on_click: bool,
    selects: Vec<(String, TreeSelectCause)>,
    legacy_selects: Vec<String>,
    opened: Vec<String>,
    toggled: Vec<(String, bool)>,
}

fn open_view(s: &OpenApp, _: &mut Cx<OpenApp>) -> El {
    let k = Kit::neutral(true);
    col().size(280.0, 240.0).child(
        Tree::new(|s: &OpenApp| &s.files, |s: &mut OpenApp| &mut s.files, file_label)
            .name("Explorer")
            .row(TreeItem::file)
            .open_on_click(s.open_on_click)
            .on_select(|s: &mut OpenApp, id, _| s.legacy_selects.push(id.to_owned()))
            .on_select_with(|s: &mut OpenApp, id, cause, _| s.selects.push((id.to_owned(), cause)))
            .on_open(|s: &mut OpenApp, id, _| s.opened.push(id.to_owned()))
            .on_toggle(|s: &mut OpenApp, id, open, _| s.toggled.push((id.to_owned(), open)))
            .build(s, &k)
            .h(240.0),
    )
}

#[test]
fn select_cause_and_open_on_click_handle_pointer_keyboard_double_click_and_multi_select() {
    let mut files = FileTree::new()
        .dir("empty_folder")
        .build([("src/main.rs", ()), ("src/lib.rs", ()), ("README.md", ())])
        .multi_select(true);
    files.set_expanded("src", true);
    let app = OpenApp {
        files,
        open_on_click: true,
        selects: Vec::new(),
        legacy_selects: Vec::new(),
        opened: Vec::new(),
        toggled: Vec::new(),
    };
    let mut rt = Runtime::new(app, open_view, (280.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Plain single click on leaf invokes `on_select_with(Pointer)` + `on_open` once.
    let (mx, my) = center(row_rect(&rt, "src/main.rs"));
    click(&mut rt, mx, my, 0.01);
    assert_eq!(rt.state.selects, [("src/main.rs".into(), TreeSelectCause::Pointer)]);
    assert_eq!(rt.state.legacy_selects, ["src/main.rs"]);
    assert_eq!(rt.state.opened, ["src/main.rs"]);

    // Rapid second click (double-click window) must NOT triple-fire `on_open` via `on_double_press`.
    click(&mut rt, mx, my, 0.05);
    assert_eq!(rt.state.opened.len(), 2, "two clicks fire on_open twice, never three times");

    // Plain click on a folder (populated or empty) toggles without invoking `on_open`.
    let (ex, ey) = center(row_rect(&rt, "empty_folder"));
    click(&mut rt, ex, ey, 0.2);
    assert!(rt.state.files.is_expanded("empty_folder"));
    assert_eq!(rt.state.toggled, [("empty_folder".into(), true)]);
    assert_eq!(rt.state.opened.len(), 2, "folder click never calls on_open");

    // Multi-select Shift-click and Cmd-click select leaves without invoking `on_open`.
    let (lx, ly) = center(row_rect(&rt, "src/lib.rs"));
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::NONE }));
    click(&mut rt, lx, ly, 0.3);
    let (rx, ry) = center(row_rect(&rt, "README.md"));
    rt.physical_input(PhysicalInput::Modifiers(Mods { cmd: true, ..Mods::NONE }));
    click(&mut rt, rx, ry, 0.4);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    assert_eq!(rt.state.opened.len(), 2, "Shift/Cmd clicks must not call on_open");

    // Keyboard navigation reports `TreeSelectCause::Keyboard` and never calls `on_open`,
    // while Enter on a leaf still calls `on_open`.
    rt.state.selects.clear();
    rt.key(key(Key::Up));
    rt.frame(0.5);
    assert_eq!(rt.state.selects.len(), 1);
    assert_eq!(rt.state.selects[0].1, TreeSelectCause::Keyboard);
    assert_eq!(rt.state.opened.len(), 2);
    rt.key(key(Key::Enter));
    rt.frame(0.6);
    assert_eq!(rt.state.opened.len(), 3, "Enter on leaf still opens");
}

// 3. Row drag (`on_drag_payload`, `drag_out`) + `row_el` decorator ----------------------------

struct DragApp {
    files: TreeModel<FileNode<()>>,
    opened: Vec<String>,
    selected: Vec<String>,
    dropped_on_bin: Vec<String>,
    dropped_on_folder: Vec<(String, String)>,
}

fn drag_view(s: &DragApp, _: &mut Cx<DragApp>) -> El {
    let k = Kit::neutral(true);
    let tree = Tree::new(|s: &DragApp| &s.files, |s: &mut DragApp| &mut s.files, file_label)
        .name("Files")
        .row(TreeItem::file)
        .open_on_click(true)
        .on_select(|s: &mut DragApp, id, _| s.selected.push(id.to_owned()))
        .on_open(|s: &mut DragApp, id, _| s.opened.push(id.to_owned()))
        .on_drag_payload(|_: &DragApp, id| Some(DragPayload::new(id.to_owned())))
        .drag_out(|_: &DragApp, id| Some(DragItem::new().file(id)))
        .row_el(|_: &DragApp, node, r, el| {
            let mut el = el.drag_preview_label(node.name.clone());
            if node.dir && !r.is_editing() {
                let target_dir = r.id.to_owned();
                el = el
                    .accepts_payload(|_: &DragApp, p| p.is::<String>())
                    .on_payload_drop(move |s: &mut DragApp, p, _, _| {
                        if let Some(src) = p.downcast_ref::<String>() {
                            s.dropped_on_folder.push((src.clone(), target_dir.clone()));
                        }
                    });
            }
            el
        })
        .build(s, &k)
        .size(200.0, 200.0);
    let drop_bin = el()
        .key("drop-bin")
        .size(120.0, 200.0)
        .accepts_payload(|_: &DragApp, p| p.is::<String>())
        .on_payload_drop(|s: &mut DragApp, p, _, _| {
            if let Some(src) = p.downcast_ref::<String>() {
                s.dropped_on_bin.push(src.clone());
            }
        });
    row().size(320.0, 200.0).child(tree).child(drop_bin)
}

#[test]
fn row_drag_payload_drag_out_and_row_el_handle_click_drop_and_escape_cancel() {
    let mut files = FileTree::new().dir("dest").build([("src/a.rs", ()), ("b.rs", ())]);
    files.set_expanded("src", true);
    let app = DragApp {
        files,
        opened: Vec::new(),
        selected: Vec::new(),
        dropped_on_bin: Vec::new(),
        dropped_on_folder: Vec::new(),
    };
    let mut rt = Runtime::new(app, drag_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Sub-threshold click fires normal click (select + open) and never starts an app drag.
    let (ax, ay) = center(row_rect(&rt, "src/a.rs"));
    rt.pointer_down(ax, ay);
    rt.pointer_move(ax + 1.0, ay + 1.0);
    rt.pointer_up(ax + 1.0, ay + 1.0);
    rt.frame(0.05);
    assert_eq!(rt.state.selected, ["src/a.rs"]);
    assert_eq!(rt.state.opened, ["src/a.rs"]);
    assert!(rt.state.dropped_on_bin.is_empty());

    // Drag past threshold onto `drop-bin` delivers payload and does NOT click/open the source row.
    let (bx, by) = center(row_rect(&rt, "b.rs"));
    let (dx, dy) = center(find_key(&rt, "drop-bin").unwrap().rect);
    rt.pointer_down(bx, by);
    rt.pointer_move(dx, dy);
    rt.frame(0.1);
    assert!(rt.active_app_drag().is_some(), "drag past threshold activates in-app drag");
    rt.pointer_up(dx, dy);
    rt.frame(0.15);
    assert_eq!(rt.state.dropped_on_bin, ["b.rs"]);
    assert_eq!(rt.state.opened, ["src/a.rs"], "drag release must not fire source row on_open");

    // Drag onto a folder row decorated via `row_el` delivers the drop to that folder.
    let (fx, fy) = center(row_rect(&rt, "dest"));
    rt.pointer_down(bx, by);
    rt.pointer_move(fx, fy);
    rt.frame(0.2);
    rt.pointer_up(fx, fy);
    rt.frame(0.25);
    assert_eq!(rt.state.dropped_on_folder, [("b.rs".into(), "dest".into())]);

    // Escape during an active drag cancels cleanly without committing a drop.
    rt.pointer_down(bx, by);
    rt.pointer_move(dx, dy);
    rt.frame(0.3);
    assert!(rt.active_app_drag().is_some());
    rt.key(key(Key::Escape));
    rt.frame(0.35);
    assert!(rt.active_app_drag().is_none(), "Escape cancels active app drag");
    rt.pointer_up(dx, dy);
    rt.frame(0.4);
    assert_eq!(rt.state.dropped_on_bin.len(), 1, "cancelled drag must not commit drop");
}

// 4. Inline rename: stem, Enter, Escape, blur, validation reopen, context_menu, key guard -----

struct RenameApp {
    files: TreeModel<FileNode<()>>,
    #[cfg(feature = "menu")]
    menu: Option<(String, PointerPress)>,
    renames: Vec<(String, String)>,
    cancels: Vec<String>,
    selects: Vec<String>,
    opens: Vec<String>,
    drags: usize,
    row_menus: Vec<String>,
    bg_menus: Vec<PointerPress>,
    outside_clicks: usize,
    reject_empty_or_bad: bool,
    checked: std::collections::HashSet<String>,
    use_checkboxes: bool,
}

fn rename_view(s: &RenameApp, _: &mut Cx<RenameApp>) -> El {
    let k = Kit::neutral(true);
    let mut t = Tree::new(|s: &RenameApp| &s.files, |s: &mut RenameApp| &mut s.files, file_label)
        .name("Files")
        .row(TreeItem::file)
        .open_on_click(true)
        .on_select(|s: &mut RenameApp, id, _| s.selects.push(id.to_owned()))
        .on_open(|s: &mut RenameApp, id, _| s.opens.push(id.to_owned()))
        .on_drag_payload(|s: &RenameApp, _| {
            let _ = s.drags;
            Some(DragPayload::new("row"))
        })
        .on_menu(|s: &mut RenameApp, id, p, _| {
            s.row_menus.push(id.to_owned());
            #[cfg(feature = "menu")]
            {
                s.menu = Some((id.to_owned(), p));
            }
            #[cfg(not(feature = "menu"))]
            let _ = p;
        })
        .on_background_menu(|s: &mut RenameApp, p, _| s.bg_menus.push(p))
        .on_rename(|s: &mut RenameApp, id, next, _| {
            if s.reject_empty_or_bad && (next.trim().is_empty() || next == "bad.rs") {
                s.files.begin_edit(id, next);
                return;
            }
            s.renames.push((id.to_owned(), next.to_owned()));
        })
        .on_rename_cancel(|s: &mut RenameApp, id, _| s.cancels.push(id.to_owned()));
    if s.use_checkboxes {
        t = t.checkboxes(
            |s: &RenameApp, id| Some(s.checked.contains(id)),
            |s: &mut RenameApp, id, on, _| {
                if on { s.checked.insert(id.to_owned()); } else { s.checked.remove(id); }
            },
        );
    }
    let tree = t.build(s, &k).h(200.0);
    #[cfg_attr(not(feature = "menu"), allow(unused_mut))]
    let mut layer = Vec::new();
    #[cfg(feature = "menu")]
    let tree_with_menu = {
        let target_id = s.menu.as_ref().map(|(id, _)| id.clone());
        let point = s.menu.as_ref().map(|(_, p)| *p);
        context_menu("file-ctx", tree, point)
            .item(MenuItem::new("Rename").on_select(move |s: &mut RenameApp| {
                s.menu = None;
                if let Some(id) = target_id.as_deref()
                    && let Some(name) = s.files.get(id).map(|n| n.name.clone())
                {
                    s.files.begin_edit_stem(id, name);
                }
            }))
            .on_close(|s: &mut RenameApp| s.menu = None)
            .build(&k, &mut layer)
    };
    #[cfg(not(feature = "menu"))]
    let tree_with_menu = tree;
    let outside = el()
        .key("outside-btn")
        .role("button")
        .focusable(true)
        .focus_on_press()
        .size(280.0, 40.0)
        .on_press(|s: &mut RenameApp| s.outside_clicks += 1);
    root(col().size(280.0, 240.0).child(tree_with_menu).child(outside), layer)
}

fn make_rename_rt(use_checkboxes: bool) -> Runtime<RenameApp> {
    let mut files = FileTree::new().build([("src/main.rs", ()), ("src/lib.rs", ()), ("README.md", ())]);
    files.set_expanded("src", true);
    let app = RenameApp {
        files,
        #[cfg(feature = "menu")]
        menu: None,
        renames: Vec::new(),
        cancels: Vec::new(),
        selects: Vec::new(),
        opens: Vec::new(),
        drags: 0,
        row_menus: Vec::new(),
        bg_menus: Vec::new(),
        outside_clicks: 0,
        reject_empty_or_bad: true,
        checked: std::collections::HashSet::new(),
        use_checkboxes,
    };
    let mut rt = Runtime::new(app, rename_view, (280.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn inline_rename_stem_enter_escape_blur_key_guard_and_editing_row_isolation() {
    let mut rt = make_rename_rt(true);
    let main_rect_before = row_rect(&rt, "src/main.rs");

    // Begin stem edit on `src/main.rs`: editor mounts with exact key and takes focus automatically.
    rt.update(|s, _| assert!(s.files.begin_edit_stem("src/main.rs", "main.rs")));
    rt.frame(0.01);
    rt.frame(0.02);
    let editor_el = find_key(&rt, "files-edit").expect("inline editor mounted");
    assert!(rt.state.files.editor().unwrap().focused, "inline editor gains focus on mount");
    assert_eq!(rt.state.files.editor().unwrap().selected(), "main");
    let main_rect_editing = row_rect(&rt, "src/main.rs");
    assert_eq!(main_rect_before, main_rect_editing, "row box geometry unchanged while editing");
    assert!(editor_el.rect[0] > main_rect_editing[0] + 16.0, "indent, chevron, and icon lanes preserved");

    // Typing replaces stem; Space / arrow keys stay inside editor (bind_root_key guarded).
    rt.key(key(Key::Text("app".into())));
    rt.key(key(Key::Text(" ".into())));
    rt.key(key(Key::Backspace));
    rt.key(key(Key::Down));
    rt.frame(0.03);
    assert_eq!(rt.state.files.editor().unwrap().text, "app.rs");
    assert!(rt.state.checked.is_empty(), "Space while editing must not toggle tree checkbox");

    // Outer editing row skips click/open/drag/row-menu and swallows secondary press (no bg menu).
    let row_left_x = main_rect_editing[0] + 4.0;
    let row_mid_y = main_rect_editing[1] + main_rect_editing[3] * 0.5;
    right_click(&mut rt, row_left_x, row_mid_y, 0.04);
    assert!(rt.state.row_menus.is_empty(), "editing row skips on_menu");
    assert!(rt.state.bg_menus.is_empty(), "editing row swallows secondary press");
    rt.pointer_down(row_left_x, row_mid_y);
    rt.pointer_move(row_left_x + 40.0, row_mid_y);
    rt.frame(0.05);
    assert!(rt.active_app_drag().is_none(), "editing row skips drag");
    rt.pointer_up(row_left_x + 40.0, row_mid_y);
    rt.frame(0.06);
    assert!(rt.state.opens.is_empty(), "editing row skips open");

    // Plain Enter clears edit, invokes on_rename once, and returns focus to tree root.
    rt.key(key(Key::Enter));
    rt.frame(0.07);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.renames, [("src/main.rs".into(), "app.rs".into())]);
    assert!(rt.state.cancels.is_empty());
    assert_eq!(focused_key(&rt).as_deref(), Some("files"), "Enter returns focus to tree");

    // Plain Escape cancels without calling on_rename and returns focus to tree root.
    rt.update(|s, _| assert!(s.files.begin_edit_stem("README.md", "README.md")));
    rt.frame(0.08);
    rt.frame(0.09);
    rt.key(key(Key::Text("discard".into())));
    rt.key(key(Key::Escape));
    rt.frame(0.10);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.cancels, ["README.md"]);
    assert_eq!(rt.state.renames.len(), 1, "Escape must NEVER call on_rename");
    assert_eq!(focused_key(&rt).as_deref(), Some("files"), "Escape returns focus to tree");

    // Blur (clicking outside button) commits once and does NOT steal focus from the button.
    rt.update(|s, _| assert!(s.files.begin_edit_stem("src/lib.rs", "lib.rs")));
    rt.frame(0.11);
    rt.frame(0.12);
    rt.key(key(Key::Text("mod".into())));
    rt.frame(0.13);
    let (ox, oy) = center(find_key(&rt, "outside-btn").unwrap().rect);
    click(&mut rt, ox, oy, 0.14);
    rt.frame(0.15);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.renames, [("src/main.rs".into(), "app.rs".into()), ("src/lib.rs".into(), "mod.rs".into())]);
    assert_eq!(focused_key(&rt).as_deref(), Some("outside-btn"), "blur commit must not steal focus");
}

#[cfg(feature = "menu")]
#[test]
fn inline_rename_survives_context_menu_close_and_validation_reopen() {
    let mut rt = make_rename_rt(false);

    // Open row context menu on `src/lib.rs` and settle its open animation.
    let (lx, ly) = center(row_rect(&rt, "src/lib.rs"));
    right_click(&mut rt, lx, ly, 0.01);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(rt.state.menu.is_some());

    // Click the "Rename" menu item (closes menu AND starts stem edit) and settle menu exit.
    let item = find_key(&rt, "file-ctx-item0").expect("Rename menuitem");
    let (ix, iy) = center(item.rect);
    click(&mut rt, ix, iy, 0.02);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(rt.state.menu.is_none());
    assert_eq!(rt.state.files.editing(), Some("src/lib.rs"));
    assert!(
        rt.state.files.editor().unwrap().focused,
        "inline editor focus must survive context_menu close focus-return",
    );
    assert_eq!(rt.state.files.editor().unwrap().selected(), "lib");

    // Validation rejection inside `on_rename` re-opens edit and keeps focus in the editor.
    rt.key(key(Key::Text("bad".into())));
    rt.frame(0.04);
    assert_eq!(rt.state.files.editor().unwrap().text, "bad.rs");
    rt.key(key(Key::Enter));
    rt.frame(0.05);
    assert_eq!(rt.state.files.editing(), Some("src/lib.rs"), "validation failure keeps edit open");
    assert!(rt.state.renames.is_empty());
    assert!(
        rt.state.files.editor().unwrap().focused,
        "re-opened editor must retain focus instead of returning focus to tree",
    );

    // Fixing the name and pressing Enter commits cleanly and returns focus to tree.
    rt.key(key(Key::Text("good.rs".into())));
    rt.key(key(Key::Enter));
    rt.frame(0.06);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.renames, [("src/lib.rs".into(), "good.rs".into())]);
    assert_eq!(focused_key(&rt).as_deref(), Some("files"));
}

// 5. Background menu isolation on rows, scrollbar, empty tree, and inert ----------------------

struct BgMenuApp {
    files: TreeModel<String>,
    row_menus: Vec<(String, PointerPress)>,
    bg_menus: Vec<PointerPress>,
    with_row_menu: bool,
    with_scroll_bar: bool,
    inert: bool,
}

fn owned_label(s: &String) -> &str {
    s
}

fn bg_menu_view(s: &BgMenuApp, _: &mut Cx<BgMenuApp>) -> El {
    let k = Kit::neutral(true);
    let mut t = Tree::new(|s: &BgMenuApp| &s.files, |s: &mut BgMenuApp| &mut s.files, owned_label)
        .name("Files")
        .on_background_menu(|s: &mut BgMenuApp, p, _| s.bg_menus.push(p));
    if s.with_row_menu {
        t = t.on_menu(|s: &mut BgMenuApp, id, p, _| s.row_menus.push((id.to_owned(), p)));
    }
    if s.with_scroll_bar {
        t = t.scroll_bar(true);
    }
    let tree = t.build(s, &k).h(200.0);
    col().size(260.0, 200.0).child(if s.inert { tree.inert() } else { tree })
}

#[test]
fn background_menu_isolates_rows_scrollbar_empty_tree_and_inert() {
    // A. Non-empty tree WITHOUT `on_menu`: rows swallow secondary press; empty viewport below rows opens bg menu.
    let mut short = TreeModel::new().key("files");
    short.insert(None, "a", "alpha".into());
    short.insert(None, "b", "beta".into());
    let mut rt = Runtime::new(
        BgMenuApp {
            files: short,
            row_menus: Vec::new(),
            bg_menus: Vec::new(),
            with_row_menu: false,
            with_scroll_bar: false,
            inert: false,
        },
        bg_menu_view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Right-click on row `a` must NOT leak to `on_background_menu`.
    let (ax, ay) = center(row_rect(&rt, "a"));
    right_click(&mut rt, ax, ay, 0.01);
    assert!(rt.state.bg_menus.is_empty(), "mounted row without on_menu must swallow secondary press");

    // Keyboard Shift+F10 on focused row must NOT leak to `on_background_menu`.
    click(&mut rt, ax, ay, 0.02);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::NONE } });
    rt.frame(0.03);
    assert!(rt.state.bg_menus.is_empty(), "Shift+F10 on row must not open background menu");

    // Right-click in empty viewport space below the last row fires `on_background_menu`.
    right_click(&mut rt, 60.0, 170.0, 0.04);
    assert_eq!(rt.state.bg_menus, [PointerPress { x: 60.0, y: 170.0 }]);

    // B. Overflowing tree with `scroll_bar(true)` and `on_menu`: scrollbar sits outside viewport.
    let mut tall = TreeModel::new().key("files");
    for i in 0..30 {
        tall.insert(None, format!("r{i}"), format!("Row {i}"));
    }
    let mut rt = Runtime::new(
        BgMenuApp {
            files: tall,
            row_menus: Vec::new(),
            bg_menus: Vec::new(),
            with_row_menu: true,
            with_scroll_bar: true,
            inert: false,
        },
        bg_menu_view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let bar = find_key(&rt, "scroll-bar").expect("scroll-bar mounted");
    let (sx, sy) = center(bar.rect);
    right_click(&mut rt, sx, sy, 0.05);
    assert!(rt.state.bg_menus.is_empty(), "secondary press on scroll-bar must not fire background menu");
    assert!(rt.state.row_menus.is_empty(), "secondary press on scroll-bar must not fire row menu");

    // Right-click on row fires row menu only.
    let (rx, ry) = center(row_rect(&rt, "r0"));
    right_click(&mut rt, rx, ry, 0.06);
    assert_eq!(rt.state.row_menus.len(), 1);
    assert_eq!(rt.state.row_menus[0].0, "r0");
    assert!(rt.state.bg_menus.is_empty());

    // C. Empty tree (`count == 0`): right-click AND keyboard Menu/Shift+F10 fire `on_background_menu`.
    let mut rt = Runtime::new(
        BgMenuApp {
            files: TreeModel::new().key("files"),
            row_menus: Vec::new(),
            bg_menus: Vec::new(),
            with_row_menu: true,
            with_scroll_bar: true,
            inert: false,
        },
        bg_menu_view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    right_click(&mut rt, 80.0, 90.0, 0.01);
    assert_eq!(rt.state.bg_menus, [PointerPress { x: 80.0, y: 90.0 }]);
    rt.key(key(Key::Tab));
    rt.frame(0.02);
    rt.key(key(Key::ContextMenu));
    rt.frame(0.03);
    assert_eq!(rt.state.bg_menus.len(), 2, "ContextMenu key on empty focused tree fires background menu");

    // D. Inert tree suppresses `on_background_menu` on both empty and non-empty trees.
    for empty in [true, false] {
        let mut files = TreeModel::new().key("files");
        if !empty {
            files.insert(None, "a", "alpha".into());
        }
        let mut rt = Runtime::new(
            BgMenuApp {
                files,
                row_menus: Vec::new(),
                bg_menus: Vec::new(),
                with_row_menu: false,
                with_scroll_bar: false,
                inert: true,
            },
            bg_menu_view,
            (260.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        right_click(&mut rt, 60.0, 170.0, 0.01);
        rt.key(key(Key::ContextMenu));
        rt.frame(0.02);
        assert!(rt.state.bg_menus.is_empty(), "inert tree must never fire background menu (empty={empty})");
    }
}

#[test]
fn filtered_folder_without_matching_children_never_opens_as_file() {
    let mut files = FileTree::new()
        .dir("assets")
        .build([("assets/logo.png", ()), ("src/main.rs", ())]);
    // Matching only the folder name `assets` leaves it visible with `expanded == None` (no shown children).
    files.filter(|n| n.name == "assets");
    assert_eq!(files.visible_len(), 1);
    assert!(files.is_branch("assets"));
    assert_eq!(files.row(0).unwrap().1.expanded, None);

    // 1. With `open_on_click(true)`: clicking the filtered folder selects it and NEVER calls `on_open`.
    let mut rt = Runtime::new(
        OpenApp {
            files,
            open_on_click: true,
            selects: Vec::new(),
            legacy_selects: Vec::new(),
            opened: Vec::new(),
            toggled: Vec::new(),
        },
        open_view,
        (280.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (ax, ay) = center(row_rect(&rt, "assets"));
    click(&mut rt, ax, ay, 0.01);
    assert_eq!(rt.state.selects, [("assets".into(), TreeSelectCause::Pointer)]);
    assert!(rt.state.opened.is_empty(), "filtered folder click with open_on_click(true) must not call on_open");

    // 2. With `open_on_click(false)`: double-clicking the filtered folder also NEVER calls `on_open`.
    rt.update(|s, _| s.open_on_click = false);
    rt.frame(0.2);
    click(&mut rt, ax, ay, 0.21);
    click(&mut rt, ax, ay, 0.25);
    assert!(rt.state.opened.is_empty(), "double-clicking filtered folder must not call on_open");
}

#[test]
fn filtered_out_begin_edit_returns_false_and_keeps_keyboard_navigation_responsive() {
    let mut rt = make_rename_rt(false);
    rt.update(|s, _| s.files.filter(|n| n.name == "README.md" || n.name == "lib.rs"));
    rt.frame(0.01);

    // Filtered-out node `src/main.rs` refuses inline edit and stays unmounted.
    rt.update(|s, _| {
        assert!(!s.files.begin_edit_stem("src/main.rs", "main.rs"));
        assert!(!s.files.begin_edit("src/main.rs", "main.rs"));
    });
    rt.frame(0.02);
    assert_eq!(rt.state.files.editing(), None);
    assert!(find_key(&rt, "files-edit").is_none());

    // Root tree keyboard navigation stays completely responsive.
    rt.key(key(Key::Tab));
    rt.frame(0.03);
    assert_eq!(focused_key(&rt).as_deref(), Some("files"));
    rt.key(key(Key::Down));
    rt.frame(0.04);
    assert_eq!(rt.state.files.cursor(), Some("src"));
    rt.key(key(Key::Down));
    rt.frame(0.05);
    assert_eq!(rt.state.files.cursor(), Some("src/lib.rs"));
    rt.key(key(Key::Down));
    rt.frame(0.06);
    assert_eq!(rt.state.files.cursor(), Some("README.md"));

    // Starting edit on a visible row then filtering it away also clears edit and keeps keys responsive.
    rt.update(|s, _| {
        s.files.select("src/lib.rs");
        assert!(s.files.begin_edit_stem("src/lib.rs", "lib.rs"));
    });
    rt.frame(0.07);
    rt.frame(0.08);
    assert_eq!(rt.state.files.editing(), Some("src/lib.rs"));
    rt.update(|s, _| s.files.filter(|n| n.name == "README.md"));
    rt.frame(0.09);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.files.cursor(), None);
    rt.update(|_, tx| tx.focus("files", true));
    rt.frame(0.10);
    rt.key(key(Key::Down));
    rt.frame(0.11);
    assert_eq!(rt.state.files.cursor(), Some("README.md"));
}

#[test]
fn switching_begin_edit_to_another_row_ignores_stale_blur_from_previous_editor() {
    let mut rt = make_rename_rt(false);
    rt.update(|s, _| assert!(s.files.begin_edit_stem("src/main.rs", "main.rs")));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.files.editing(), Some("src/main.rs"));
    assert!(rt.state.files.editor().unwrap().focused);

    rt.key(key(Key::Text("draft".into())));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.files.editor().unwrap().text, "draft.rs");

    // Switching directly to another row unmounts the previous focused editor; its blur callback
    // must not steal, commit, or cancel the newly opened edit.
    rt.update(|s, _| assert!(s.files.begin_edit_stem("src/lib.rs", "lib.rs")));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.files.editing(), Some("src/lib.rs"));
    assert!(rt.state.renames.is_empty(), "stale blur from previous editor must not commit rename");
    assert!(rt.state.cancels.is_empty());
    assert_eq!(rt.state.files.editor().unwrap().text, "lib.rs");
    assert!(rt.state.files.editor().unwrap().focused, "new row editor gains focus");

    rt.key(key(Key::Text("mod".into())));
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(rt.state.renames, [("src/lib.rs".into(), "mod.rs".into())]);
}

#[test]
fn on_rename_chaining_begin_edit_to_offscreen_virtual_row_reveals_and_focuses_it() {
    struct ChainApp {
        files: TreeModel<String>,
        renames: Vec<(String, String)>,
    }
    fn chain_view(s: &ChainApp, _: &mut Cx<ChainApp>) -> El {
        let k = Kit::neutral(true);
        col().size(260.0, 200.0).child(
            Tree::new(|s: &ChainApp| &s.files, |s: &mut ChainApp| &mut s.files, owned_label)
                .name("Files")
                .on_rename(|s: &mut ChainApp, id, next, _| {
                    s.renames.push((id.to_owned(), next.to_owned()));
                    if id == "r0" {
                        assert!(s.files.begin_edit("r100", "Row 100"));
                    }
                })
                .build(s, &k)
                .h(200.0),
        )
    }
    let mut files = TreeModel::new().key("files");
    for i in 0..120 {
        files.insert(None, format!("r{i}"), format!("Row {i}"));
    }
    let mut rt = Runtime::new(
        ChainApp { files, renames: Vec::new() },
        chain_view,
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(find_key(&rt, "r100").is_none(), "target row starts virtualized offscreen");

    rt.update(|s, _| assert!(s.files.begin_edit("r0", "Row 0")));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.files.editor().unwrap().focused);

    rt.key(key(Key::Text("First".into())));
    rt.key(key(Key::Enter));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.renames, [("r0".into(), "First".into())]);
    assert_eq!(rt.state.files.editing(), Some("r100"));
    let target = row_rect(&rt, "r100");
    assert!(target[1] >= -1.0 && target[1] + target[3] <= 201.0, "chained row {target:?} revealed in viewport");
    let editor = find_key(&rt, "files-edit").expect("chained inline editor mounted");
    assert!((editor.rect[1] - target[1]).abs() <= 4.0, "editor aligns with revealed chained row");
    assert!(rt.state.files.editor().unwrap().focused, "chained inline editor gains focus");

    rt.key(key(Key::Text("Hundred".into())));
    rt.key(key(Key::Enter));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.files.editing(), None);
    assert_eq!(
        rt.state.renames,
        [("r0".into(), "First".into()), ("r100".into(), "Hundred".into())],
    );
    assert_eq!(focused_key(&rt).as_deref(), Some("files"));
}
