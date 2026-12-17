use std::collections::HashSet;

use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, el};

use super::*;
use crate::{Checkbox, Kit, State};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node.get("states")
        .and_then(|s| s.as_array())
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

fn find_row<S>(rt: &Runtime<S>, row_id: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.role == "treeitem" && e.key.as_deref() == Some(row_id))
        .unwrap_or_else(|| panic!("row {row_id:?} not found"))
}

fn find_row_child<S>(rt: &Runtime<S>, row_id: &str, suffix: &str) -> rune::ElementInfo {
    let row = find_row(rt, row_id);
    let target = format!("{}{suffix}", row.path);
    rt.elements()
        .into_iter()
        .find(|e| e.path == target)
        .unwrap_or_else(|| panic!("element {target:?} not found"))
}

fn center(rect: [f32; 4]) -> (f32, f32) {
    (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5)
}

fn click<S>(rt: &mut Runtime<S>, rect: [f32; 4], t: f64) {
    let (x, y) = center(rect);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(t);
}

fn tap<S>(rt: &mut Runtime<S>, rect: [f32; 4], id: u64, t: f64) {
    let (x, y) = center(rect);
    rt.touch(id, TouchPhase::Started, x, y, t);
    rt.touch(id, TouchPhase::Ended, x, y, t + 0.01);
    rt.frame(t + 0.02);
}

// TreeItem::leading ------------------------------------------------------------------------

struct LeadingApp {
    files: TreeModel<FileNode<()>>,
    chevron_only: bool,
    rtl: bool,
    leading_clicks: Vec<String>,
    selected: Vec<String>,
    opened: Vec<String>,
    toggled: Vec<(String, bool)>,
}

fn sample_file_tree() -> TreeModel<FileNode<()>> {
    let mut m = FileTree::new()
        .key("lead-tree")
        .compact_folders(false)
        .build([("src/a.rs", ()), ("src/b.rs", ()), ("README.md", ())]);
    m.set_expanded("src", true);
    m
}

fn leading_view(s: &LeadingApp, _: &mut Cx<LeadingApp>) -> El {
    let k = Kit::neutral(true);
    let style = TreeStyle::from_kit(&k).chevron_only_folders(s.chevron_only);
    let row_k = k.clone();
    let tree = Tree::new(|s: &LeadingApp| &s.files, |s: &mut LeadingApp| &mut s.files, FileNode::label)
        .name("Files")
        .style(style)
        .right_to_left(s.rtl)
        .row(move |n, r| {
            let id = n.path.clone();
            let lead = match n.path.as_str() {
                "src/b.rs" => Checkbox::new(false).label("Locked").hide_label().state(State::Disabled).build(&row_k),
                "README.md" => el()
                    .key("lead-box")
                    .role("checkbox")
                    .label("Pin README")
                    .size(16.0, 16.0)
                    .focusable(true)
                    .on_press(move |s: &mut LeadingApp| s.leading_clicks.push(id.clone())),
                _ => Checkbox::new(false)
                    .label(format!("Include {}", n.name))
                    .hide_label()
                    .on_toggle(move |s: &mut LeadingApp| s.leading_clicks.push(id.clone()))
                    .build(&row_k),
            };
            TreeItem::file(n, r).leading(lead)
        })
        .on_select(|s: &mut LeadingApp, id, _| s.selected.push(id.to_owned()))
        .on_open(|s: &mut LeadingApp, id, _| s.opened.push(id.to_owned()))
        .on_toggle(|s: &mut LeadingApp, id, open, _| s.toggled.push((id.to_owned(), open)))
        .build(s, &k)
        .h(200.0);
    let root = col().size(320.0, 200.0).child(tree);
    if s.rtl { root.dir(Direction::Rtl) } else { root }
}

fn leading_rt(chevron_only: bool, rtl: bool) -> Runtime<LeadingApp> {
    let app = LeadingApp {
        files: sample_file_tree(),
        chevron_only,
        rtl,
        leading_clicks: Vec::new(),
        selected: Vec::new(),
        opened: Vec::new(),
        toggled: Vec::new(),
    };
    let mut rt = Runtime::new(app, leading_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn leading_places_element_between_chevron_and_icon_aligned_by_depth() {
    for chevron_only in [false, true] {
        let rt = leading_rt(chevron_only, false);
        let style = TreeStyle::from_kit(&Kit::neutral(true));

        let src_row = find_row(&rt, "src");
        let src_chev = find_row_child(&rt, "src", "/chevron");
        let src_lead = find_row_child(&rt, "src", "/leading");
        let src_label = find_row_child(&rt, "src", "/label");

        let readme_lead = find_row_child(&rt, "README.md", "/leading");
        let readme_icon = find_row_child(&rt, "README.md", "/icon");
        let readme_label = find_row_child(&rt, "README.md", "/label");

        let child_lead = find_row_child(&rt, "src/a.rs", "/leading");
        let child_icon = find_row_child(&rt, "src/a.rs", "/icon");

        // Order: chevron -> leading -> icon (when shown) -> label.
        assert!(src_chev.rect[0] + src_chev.rect[2] <= src_lead.rect[0] + 0.5, "chevron_only={chevron_only}");
        assert!(src_lead.rect[0] + src_lead.rect[2] <= src_label.rect[0] + 0.5, "chevron_only={chevron_only}");
        assert!(readme_lead.rect[0] + readme_lead.rect[2] <= readme_icon.rect[0] + 0.5, "chevron_only={chevron_only}");
        assert!(readme_icon.rect[0] + readme_icon.rect[2] <= readme_label.rect[0] + 0.5, "chevron_only={chevron_only}");
        assert!(child_lead.rect[0] + child_lead.rect[2] <= child_icon.rect[0] + 0.5, "chevron_only={chevron_only}");

        // Vertically centred inside its row.
        let row_cy = src_row.rect[1] + src_row.rect[3] * 0.5;
        let lead_cy = src_lead.rect[1] + src_lead.rect[3] * 0.5;
        assert!((row_cy - lead_cy).abs() < 0.75, "leading centred vertically: row_cy={row_cy} lead_cy={lead_cy}");

        // Siblings at depth 0 (folder "src" and leaf "README.md") align their leading boxes identically.
        assert!(
            (src_lead.rect[0] - readme_lead.rect[0]).abs() < 0.5,
            "chevron_only={chevron_only}: depth-0 folder ({:?}) and leaf ({:?}) leading must line up",
            src_lead.rect,
            readme_lead.rect,
        );

        // Child at depth 1 is indented by style.indent from depth 0.
        assert!(
            ((child_lead.rect[0] - src_lead.rect[0]) - style.indent).abs() < 0.5,
            "chevron_only={chevron_only}: depth-1 leading ({}) must indent by {} from depth-0 ({})",
            child_lead.rect[0],
            style.indent,
            src_lead.rect[0],
        );
    }
}

#[test]
fn leading_isolates_clicks_double_clicks_touch_and_disabled_elements_from_row() {
    let mut rt = leading_rt(false, false);

    // Clicking the folder's leading checkbox fires only the leading handler: never selects or collapses "src".
    let src_lead = find_row_child(&rt, "src", "/leading").rect;
    click(&mut rt, src_lead, 0.01);
    assert_eq!(rt.state.leading_clicks, ["src"]);
    assert!(rt.state.selected.is_empty(), "leading click must not select row");
    assert!(rt.state.toggled.is_empty(), "leading click must not toggle folder");
    assert!(rt.state.files.is_expanded("src"), "folder stays expanded");
    assert_eq!(rt.state.files.cursor(), None);

    // Double-clicking a leaf's leading element fires only its handler, never selecting or opening the leaf.
    let readme_lead = find_row_child(&rt, "README.md", "/leading/lead-box").rect;
    click(&mut rt, readme_lead, 0.02);
    click(&mut rt, readme_lead, 0.05);
    assert_eq!(rt.state.leading_clicks, ["src", "README.md", "README.md"]);
    assert!(rt.state.selected.is_empty(), "double-clicking leading must not select row");
    assert!(rt.state.opened.is_empty(), "double-clicking leading must not open leaf");

    // Touch-tapping a leaf's leading checkbox fires only its handler, never selecting/opening.
    let a_lead = find_row_child(&rt, "src/a.rs", "/leading").rect;
    tap(&mut rt, a_lead, 1, 0.1);
    assert_eq!(rt.state.leading_clicks.last().map(String::as_str), Some("src/a.rs"));
    assert!(rt.state.selected.is_empty(), "touch tap on leading must not select row");
    assert!(rt.state.opened.is_empty(), "touch tap on leading must not open row");

    // Clicking a disabled checkbox in leading does NOT fall through to select or open the row.
    let b_lead = find_row_child(&rt, "src/b.rs", "/leading").rect;
    let clicks_before = rt.state.leading_clicks.len();
    click(&mut rt, b_lead, 0.2);
    assert_eq!(rt.state.leading_clicks.len(), clicks_before);
    assert!(rt.state.selected.is_empty(), "disabled leading must not fall through to select row");
    assert!(rt.state.opened.is_empty(), "disabled leading must not fall through to open row");

    // Clicking the row's label outside leading still selects and toggles/opens normally.
    let src_label = find_row_child(&rt, "src", "/label").rect;
    click(&mut rt, src_label, 0.3);
    assert_eq!(rt.state.selected, ["src"]);
    assert_eq!(rt.state.toggled, [("src".into(), false)]);
    assert!(!rt.state.files.is_expanded("src"));

    let readme_label = find_row_child(&rt, "README.md", "/label").rect;
    click(&mut rt, readme_label, 0.4);
    click(&mut rt, readme_label, 0.45);
    assert_eq!(rt.state.opened, ["README.md"]);
}

#[test]
fn plain_leading_preserves_own_a11y_role_and_label_inside_treeitem() {
    let rt = leading_rt(false, false);

    // Native AccessKit tree: the custom leading element keeps its role and label inside the treeitem,
    // and the transparent `leading` wrapper is omitted.
    let tree = rt.accessibility_json();
    let readme = find_a11y(&tree, "README.md").expect("README.md treeitem");
    assert_eq!(readme["role"], "tree-item");
    assert!(find_a11y(readme, "leading").is_none(), "leading wrapper must be omitted from a11y tree");
    let lead_box = find_a11y(readme, "lead-box").expect("plain leading element keeps a11y node");
    assert_eq!(lead_box["role"], "check-box");
    assert_eq!(lead_box["name"], "Pin README");

    // Web a11y mirror also exposes the plain leading element with its own label and role.
    let web = rt.a11y_json();
    assert!(web.contains("Pin README"), "web a11y mirror must expose plain leading label: {web}");
}

// Tree::checkboxes -------------------------------------------------------------------------

struct CheckApp {
    files: TreeModel<FileNode<()>>,
    checked: HashSet<String>,
    selected: Vec<String>,
    opened: Vec<String>,
    toggled: Vec<(String, bool)>,
    set_calls: Vec<(String, bool)>,
    inert: bool,
    rtl: bool,
    propagate: bool,
}

impl CheckApp {
    fn check_state(&self, id: &str) -> Option<bool> {
        if !self.files.is_branch(id) {
            return Some(self.checked.contains(id));
        }
        let mut total = 0usize;
        let mut on = 0usize;
        for n in self.files.subtree(id).filter(|n| !n.dir) {
            total += 1;
            if self.checked.contains(&n.path) {
                on += 1;
            }
        }
        if total == 0 {
            Some(self.checked.contains(id))
        } else if on == 0 {
            Some(false)
        } else if on == total {
            Some(true)
        } else {
            None
        }
    }

    fn set_checked(&mut self, id: &str, on: bool) {
        self.set_calls.push((id.to_owned(), on));
        if self.propagate && self.files.is_branch(id) {
            let leaves: Vec<String> = self
                .files
                .subtree(id)
                .filter(|n| !n.dir)
                .map(|n| n.path.clone())
                .collect();
            for leaf in leaves {
                if on {
                    self.checked.insert(leaf);
                } else {
                    self.checked.remove(&leaf);
                }
            }
        } else if on {
            self.checked.insert(id.to_owned());
        } else {
            self.checked.remove(id);
        }
    }
}

fn check_model() -> TreeModel<FileNode<()>> {
    let mut m = FileTree::new()
        .key("chk-tree")
        .compact_folders(false)
        .build([
            ("src/a.rs", ()),
            ("src/b.rs", ()),
            ("docs/guide.md", ()),
            ("tests/t.rs", ()),
            ("README.md", ()),
        ]);
    m.expand_all();
    m
}

fn check_view(s: &CheckApp, _: &mut Cx<CheckApp>) -> El {
    let k = Kit::neutral(true);
    let tree = Tree::new(|s: &CheckApp| &s.files, |s: &mut CheckApp| &mut s.files, FileNode::label)
        .name("Files")
        .right_to_left(s.rtl)
        .row(TreeItem::file)
        .checkboxes(
            |s: &CheckApp, id: &str| s.check_state(id),
            |s: &mut CheckApp, id: &str, on: bool, _| s.set_checked(id, on),
        )
        .on_select(|s: &mut CheckApp, id, _| s.selected.push(id.to_owned()))
        .on_open(|s: &mut CheckApp, id, _| s.opened.push(id.to_owned()))
        .on_toggle(|s: &mut CheckApp, id, open, _| s.toggled.push((id.to_owned(), open)))
        .build(s, &k)
        .h(220.0);
    let after = el().key("after").role("button").label("After").size(80.0, 24.0).focusable(true).on_press(|_: &mut CheckApp| {});
    let root = col().size(320.0, 260.0).child(if s.inert { tree.inert() } else { tree }).child(after);
    if s.rtl { root.dir(Direction::Rtl) } else { root }
}

fn check_rt(inert: bool, rtl: bool) -> Runtime<CheckApp> {
    let mut checked = HashSet::new();
    // src has a.rs checked and b.rs unchecked -> indeterminate (None).
    // tests has t.rs checked -> checked (Some(true)).
    // docs has guide.md unchecked -> unchecked (Some(false)).
    checked.insert("src/a.rs".into());
    checked.insert("tests/t.rs".into());
    let app = CheckApp {
        files: check_model(),
        checked,
        selected: Vec::new(),
        opened: Vec::new(),
        toggled: Vec::new(),
        set_calls: Vec::new(),
        inert,
        rtl,
        propagate: true,
    };
    let mut rt = Runtime::new(app, check_view, (320.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn checkboxes_renders_tri_state_clicks_without_row_side_effects_and_supports_app_propagation() {
    let mut rt = check_rt(false, false);

    assert_eq!(rt.state.check_state("src"), None, "src starts indeterminate");
    assert_eq!(rt.state.check_state("tests"), Some(true), "tests starts checked");
    assert_eq!(rt.state.check_state("docs"), Some(false), "docs starts unchecked");

    // Clicking the indeterminate folder's checkbox sets it to true (and app propagates to all children),
    // without selecting or collapsing "src".
    let src_cb = find_row_child(&rt, "src", "/leading/checkbox").rect;
    click(&mut rt, src_cb, 0.01);
    assert_eq!(rt.state.set_calls, [("src".into(), true)]);
    assert_eq!(rt.state.check_state("src"), Some(true));
    assert_eq!(rt.state.check_state("src/a.rs"), Some(true));
    assert_eq!(rt.state.check_state("src/b.rs"), Some(true));
    assert!(rt.state.selected.is_empty(), "checkbox click must not select row");
    assert!(rt.state.toggled.is_empty(), "checkbox click must not collapse folder");
    assert!(rt.state.files.is_expanded("src"));

    // Clicking checked "src" again unchecks it (and its children).
    click(&mut rt, src_cb, 0.1);
    assert_eq!(rt.state.set_calls.last(), Some(&("src".into(), false)));
    assert_eq!(rt.state.check_state("src"), Some(false));
    assert_eq!(rt.state.check_state("src/a.rs"), Some(false));
    assert_eq!(rt.state.check_state("src/b.rs"), Some(false));

    // Double-clicking a leaf's checkbox toggles twice and never opens or selects the leaf.
    let readme_cb = find_row_child(&rt, "README.md", "/leading/checkbox").rect;
    click(&mut rt, readme_cb, 0.2);
    click(&mut rt, readme_cb, 0.24);
    assert_eq!(rt.state.check_state("README.md"), Some(false));
    assert!(rt.state.opened.is_empty(), "double-clicking checkbox must not open leaf");
    assert!(rt.state.selected.is_empty(), "clicking leaf checkbox must not select row");

    // Touch-tapping a leaf checkbox toggles only the checkbox.
    let a_cb = find_row_child(&rt, "src/a.rs", "/leading/checkbox").rect;
    tap(&mut rt, a_cb, 7, 0.3);
    assert_eq!(rt.state.check_state("src/a.rs"), Some(true));
    assert_eq!(rt.state.check_state("src"), None, "one of two children checked makes parent indeterminate");
    assert!(rt.state.selected.is_empty());
    assert!(rt.state.opened.is_empty());
}

#[test]
fn checkboxes_space_toggles_focused_row_while_enter_opens_or_toggles_folder() {
    let mut rt = check_rt(false, false);

    // Focus the tree via Tab; no cursor yet, so Space is ignored.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.files.cursor(), None);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.set_calls.is_empty(), "Space with no cursor does nothing");

    // Down moves cursor to first row ("docs", unchecked branch).
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.files.cursor(), Some("docs"));
    assert_eq!(rt.state.check_state("docs"), Some(false));
    assert!(rt.state.files.is_expanded("docs"));

    // Space toggles "docs" checkbox to true WITHOUT collapsing it or firing on_toggle/on_open.
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.check_state("docs"), Some(true));
    assert!(rt.state.files.is_expanded("docs"), "Space must not collapse branch");
    assert!(rt.state.toggled.is_empty(), "Space must not fire on_toggle");
    assert!(rt.state.opened.is_empty(), "Space must not fire on_open");

    // Key-repeat Space is consumed without flipping back.
    rt.repeat_key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.check_state("docs"), Some(true), "key repeat Space must not toggle again");

    // Enter on branch "docs" still collapses it and fires on_toggle without changing its checkbox.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.files.is_expanded("docs"), "Enter still collapses branch");
    assert_eq!(rt.state.toggled, [("docs".into(), false)]);
    assert_eq!(rt.state.check_state("docs"), Some(true), "Enter must not toggle checkbox");

    // Move cursor to leaf "README.md".
    rt.state.files.select("README.md");
    rt.frame(0.0);
    assert_eq!(rt.state.check_state("README.md"), Some(false));

    // Space toggles "README.md" checkbox without calling on_open.
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.check_state("README.md"), Some(true));
    assert!(rt.state.opened.is_empty(), "Space on leaf must not call on_open");

    // Enter on leaf "README.md" calls on_open without changing its checkbox.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.opened, ["README.md"]);
    assert_eq!(rt.state.check_state("README.md"), Some(true), "Enter on leaf must not toggle checkbox");

    // Inert tree ignores checkbox clicks and Space.
    let mut inert_rt = check_rt(true, false);
    inert_rt.state.files.select("README.md");
    inert_rt.frame(0.0);
    let cb = find_row_child(&inert_rt, "README.md", "/leading/checkbox").rect;
    click(&mut inert_rt, cb, 0.01);
    inert_rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    inert_rt.frame(0.02);
    assert!(inert_rt.state.set_calls.is_empty(), "inert tree ignores checkbox click and Space");
}

#[test]
fn checkboxes_reports_checked_unchecked_mixed_on_treeitem_in_a11y_without_extra_tab_stops() {
    let mut rt = check_rt(false, false);

    // Native AccessKit tree reports checked / unchecked / mixed directly on each treeitem,
    // alongside expanded/level, with no redundant child checkbox nodes.
    let tree = rt.accessibility_json();
    let src = find_a11y(&tree, "src").expect("src treeitem");
    let tests = find_a11y(&tree, "tests").expect("tests treeitem");
    let docs = find_a11y(&tree, "docs").expect("docs treeitem");
    let a_rs = find_a11y(&tree, "src/a.rs").expect("src/a.rs treeitem");
    let b_rs = find_a11y(&tree, "src/b.rs").expect("src/b.rs treeitem");

    assert_eq!(src["role"], "tree-item");
    assert!(has_state(src, "mixed"), "partly checked parent reports mixed: {src}");
    assert!(has_state(src, "expanded"), "expanded parent still reports expanded: {src}");
    assert!(find_a11y(src, "checkbox").is_none(), "visual checkbox inside Tree::checkboxes is a11y_hidden");

    assert!(has_state(tests, "checked"), "all-checked parent reports checked: {tests}");
    assert!(has_state(docs, "unchecked"), "unchecked parent reports unchecked: {docs}");
    assert!(has_state(a_rs, "checked"), "checked leaf reports checked: {a_rs}");
    assert!(has_state(b_rs, "unchecked"), "unchecked leaf reports unchecked: {b_rs}");

    // Web a11y mirror reports aria-checked="mixed" / "true" / "false" on the treeitem nodes.
    let web_items: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().expect("json array");
    let web_checked = |row_id: &str| {
        let row_path = find_row(&rt, row_id).path;
        web_items
            .iter()
            .find(|it| it["p"].as_str() == Some(row_path.as_str()))
            .unwrap_or_else(|| panic!("web a11y item for {row_id:?} ({row_path}) not found"))["c"]
            .as_str()
            .map(str::to_owned)
    };
    assert_eq!(web_checked("src").as_deref(), Some("mixed"));
    assert_eq!(web_checked("tests").as_deref(), Some("true"));
    assert_eq!(web_checked("docs").as_deref(), Some("false"));
    assert_eq!(web_checked("src/a.rs").as_deref(), Some("true"));
    assert_eq!(web_checked("src/b.rs").as_deref(), Some("false"));

    // Updating state updates the a11y tree to match (src becomes checked once b.rs is checked).
    let b_cb = find_row_child(&rt, "src/b.rs", "/leading/checkbox").rect;
    click(&mut rt, b_cb, 0.01);
    let tree2 = rt.accessibility_json();
    let src2 = find_a11y(&tree2, "src").unwrap();
    assert!(has_state(src2, "checked"), "src transitions from mixed to checked: {src2}");

    // Tab enters the tree and the next Tab moves straight to "after" (checkboxes are not extra Tab stops).
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.02);
    assert!(find_a11y(&rt.accessibility_json(), "chk-tree").is_some_and(|n| has_state(n, "focused")));
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.03);
    assert!(
        find_a11y(&rt.accessibility_json(), "after").is_some_and(|n| has_state(n, "focused")),
        "second Tab must leave the checkbox tree directly to the next control",
    );
}

#[test]
fn leading_and_checkboxes_work_in_rtl() {
    let mut rt = check_rt(false, true);
    let src_chev = find_row_child(&rt, "src", "/chevron").rect;
    let src_lead = find_row_child(&rt, "src", "/leading").rect;
    let src_label = find_row_child(&rt, "src", "/label").rect;

    // In RTL: chevron sits to the right of leading, and leading to the right of the label.
    assert!(src_chev[0] >= src_lead[0] + src_lead[2] - 0.5, "RTL chevron right of leading: chev={src_chev:?} lead={src_lead:?}");
    assert!(src_lead[0] >= src_label[0] + src_label[2] - 0.5, "RTL leading right of label: lead={src_lead:?} label={src_label:?}");

    // Clicking the RTL checkbox toggles only the checkbox without selecting or collapsing the row.
    let src_cb = find_row_child(&rt, "src", "/leading/checkbox").rect;
    click(&mut rt, src_cb, 0.01);
    assert_eq!(rt.state.check_state("src"), Some(true));
    assert!(rt.state.selected.is_empty());
    assert!(rt.state.toggled.is_empty());
}