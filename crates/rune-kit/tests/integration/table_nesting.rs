//! Table: collapsible nested rows (`role("treegrid")`), disclosure chevron isolation, RTL layout
//! and mirroring, `Left`/`Right` tree keyboard navigation with `scroll_wide` fallback,
//! column-aligned group totals, `El::column_span` spanned group headers, custom `tree_column`,
//! and virtualised large trees.

use std::borrow::Cow;
use std::collections::HashSet;

use rune::runtime::ElementInfo;
use rune::{Align, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col};
use rune_kit::{Cell, Kit, Table, TableColumn, TableRowNesting, TableState};
use rune::rune_json::Value;

use crate::support::{find_all, settle};

const W: f32 = 520.0;
const H: f32 = 300.0;

#[derive(Clone)]
struct Node {
    id: String,
    name: String,
    cpu: String,
    ram: String,
    branch: bool,
    spanned: bool,
    children: Vec<Node>,
}

impl Node {
    fn group(id: &str, name: &str, cpu: &str, ram: &str, children: Vec<Node>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            cpu: cpu.into(),
            ram: ram.into(),
            branch: true,
            spanned: false,
            children,
        }
    }

    fn spanned_group(id: &str, name: &str, children: Vec<Node>) -> Self {
        Self { spanned: true, ..Self::group(id, name, "", "", children) }
    }

    fn leaf(id: &str, name: &str, cpu: &str, ram: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            cpu: cpu.into(),
            ram: ram.into(),
            branch: false,
            spanned: false,
            children: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct FlatRow {
    id: String,
    name: String,
    cpu: String,
    ram: String,
    nesting: TableRowNesting,
}

struct App {
    roots: Vec<Node>,
    open: HashSet<String>,
    visible: Vec<FlatRow>,
    table: TableState,
    nesting_enabled: bool,
    attach_toggle: bool,
    auto_apply_toggle: bool,
    tree_column: Option<String>,
    tree_indent: Option<f32>,
    scroll_wide: bool,
    virtual_columns: bool,
    frozen_columns: usize,
    extra_cols: usize,
    col_w: f32,
    rtl: bool,
    toggled: Vec<(String, bool)>,
    selected: Vec<String>,
    opened: Vec<String>,
    unhandled: Vec<Key>,
}

impl App {
    fn new(roots: Vec<Node>, initially_open: &[&str]) -> Self {
        let open: HashSet<String> = initially_open.iter().map(|s| (*s).to_owned()).collect();
        let mut app = Self {
            roots,
            open,
            visible: Vec::new(),
            table: TableState::new().key("tbl"),
            nesting_enabled: true,
            attach_toggle: true,
            auto_apply_toggle: true,
            tree_column: None,
            tree_indent: None,
            scroll_wide: false,
            virtual_columns: false,
            frozen_columns: 0,
            extra_cols: 0,
            col_w: 120.0,
            rtl: false,
            toggled: Vec::new(),
            selected: Vec::new(),
            opened: Vec::new(),
            unhandled: Vec::new(),
        };
        app.rebuild_visible();
        app
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        fn push_all(nodes: &[Node], depth: u32, open: &HashSet<String>, out: &mut Vec<FlatRow>) {
            for n in nodes {
                let is_open = open.contains(&n.id);
                let mut nesting = if n.branch {
                    TableRowNesting::branch(depth, is_open)
                } else {
                    TableRowNesting::leaf(depth)
                };
                if n.spanned {
                    nesting = nesting.span_columns(true);
                }
                out.push(FlatRow {
                    id: n.id.clone(),
                    name: n.name.clone(),
                    cpu: n.cpu.clone(),
                    ram: n.ram.clone(),
                    nesting,
                });
                if n.branch && is_open {
                    push_all(&n.children, depth + 1, open, out);
                }
            }
        }
        push_all(&self.roots, 0, &self.open, &mut self.visible);
    }

    fn apply_toggle(&mut self, id: &str, open: bool) {
        self.toggled.push((id.to_owned(), open));
        if self.auto_apply_toggle {
            if open {
                self.open.insert(id.to_owned());
            } else {
                self.open.remove(id);
            }
            self.rebuild_visible();
        }
    }
}

fn sample_roots() -> Vec<Node> {
    vec![
        Node::group(
            "g0",
            "Cluster Alpha",
            "12 vCPU",
            "48 GB",
            vec![
                Node::group(
                    "sub",
                    "Web Pool",
                    "8 vCPU",
                    "32 GB",
                    vec![Node::leaf("vm-sub", "web-01", "4 vCPU", "16 GB")],
                ),
                Node::leaf("vm0", "db-01", "4 vCPU", "16 GB"),
            ],
        ),
        Node::group("empty", "Empty Group", "0 vCPU", "0 GB", vec![]),
        Node::leaf("solo", "bastion", "2 vCPU", "4 GB"),
    ]
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut t = Table::new(
        |s: &App| &s.table,
        |s: &mut App| &mut s.table,
        |s: &App| s.visible.len(),
        |s: &App, i| Cow::Borrowed(s.visible[i].id.as_str()),
    )
    .name("VMs")
    .scroll_wide(s.scroll_wide)
    .virtual_columns(s.virtual_columns)
    .frozen_columns(s.frozen_columns)
    .on_select(|s: &mut App, id, _| s.selected.push(id.to_owned()))
    .on_open(|s: &mut App, id, _| s.opened.push(id.to_owned()));

    if s.scroll_wide {
        t = t
            .column(TableColumn::new("name", "Name").width(180.0))
            .column(TableColumn::new("cpu", "CPU").width(s.col_w).align(Align::End))
            .column(TableColumn::new("ram", "RAM").width(s.col_w).align(Align::End));
        for c in 0..s.extra_cols {
            t = t.column(TableColumn::new(format!("x{c}"), format!("Extra {c}")).width(s.col_w));
        }
    } else {
        t = t
            .column(TableColumn::new("name", "Name").flex(1.0).min(120.0))
            .column(TableColumn::new("cpu", "CPU").width(100.0).align(Align::End))
            .column(TableColumn::new("ram", "RAM").width(100.0).align(Align::End));
    }

    if s.nesting_enabled {
        t = t.row_nesting(|s: &App, i| s.visible[i].nesting);
    }
    if let Some(col) = &s.tree_column {
        t = t.tree_column(col.clone());
    }
    if let Some(indent) = s.tree_indent {
        t = t.tree_indent(indent);
    }
    if s.attach_toggle {
        t = t.on_toggle(|s: &mut App, id, open, _| s.apply_toggle(id, open));
    }

    let table_el = t
        .cell(|s: &App, i, col| match col {
            "name" => Cell::text(&s.visible[i].name),
            "cpu" => Cell::text(&s.visible[i].cpu).mono(),
            "ram" => Cell::text(&s.visible[i].ram).mono(),
            _ => Cell::text(format!("{}:{col}", s.visible[i].id)).muted(),
        })
        .build(s, &k)
        .h(H);

    let root = col().size(W, H).child(table_el);
    if s.rtl { root.dir(Direction::Rtl) } else { root }
}

fn mount(app: App) -> Runtime<App> {
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        s.unhandled.push(ev.key.clone());
        true
    });
    settle(&mut rt, 1.0 / 60.0, 120);
    rt
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(Value::as_str) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &Value, state: &str) -> bool {
    node.get("states")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(state)))
}

fn row_el(rt: &Runtime<App>, id: &str) -> ElementInfo {
    find_all(rt, |e| e.role == "row" && e.key.as_deref() == Some(id))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("row {id:?} not found"))
}

fn header_el(rt: &Runtime<App>, col: &str) -> ElementInfo {
    find_all(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(col))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("header {col:?} not found"))
}

fn row_cell_el(rt: &Runtime<App>, row_id: &str, col_id: &str) -> ElementInfo {
    let r = row_el(rt, row_id);
    let prefix = format!("{}/{col_id}", r.path);
    find_all(rt, |e| e.role == "gridcell" && e.path == prefix)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("cell {row_id}/{col_id} not found"))
}

fn chevron_el(rt: &Runtime<App>, row_id: &str, col_id: &str) -> Option<ElementInfo> {
    let r = row_el(rt, row_id);
    let target = format!("{}/{col_id}/chevron", r.path);
    find_all(rt, |e| e.path == target).into_iter().next()
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn click_at(rt: &mut Runtime<App>, x: f32, y: f32, dt: f64) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(dt);
}

fn press_key(rt: &mut Runtime<App>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    settle(rt, 1.0 / 60.0, 60);
}

fn focus_table(rt: &mut Runtime<App>) {
    rt.update(|_, tx| tx.focus("tbl", true));
    settle(rt, 1.0 / 60.0, 60);
}

#[test]
fn flat_table_stays_grid_without_nesting_or_tree_chrome() {
    let mut app = App::new(sample_roots(), &["g0"]);
    app.nesting_enabled = false;
    app.scroll_wide = true;
    app.extra_cols = 6;
    let mut rt = mount(app);

    let root_info = find_all(&rt, |e| e.key.as_deref() == Some("tbl")).remove(0);
    assert_eq!(root_info.role, "grid", "flat table keeps role=\"grid\" even when on_toggle is attached");

    let a11y = rt.accessibility_json();
    let grid = find_a11y(&a11y, "tbl").expect("tbl a11y node");
    assert_eq!(grid["role"], "grid");

    let g0 = find_a11y(&a11y, "g0").expect("g0 row");
    assert!(g0["level"].is_null(), "flat row has no aria-level");
    assert!(!has_state(g0, "expanded") && !has_state(g0, "collapsed"));
    assert!(chevron_el(&rt, "g0", "name").is_none(), "flat table renders no chevron");

    // Left/Right continue scrolling wide flat tables sideways.
    focus_table(&mut rt);
    rt.update(|s, _| s.table.select("g0"));
    settle(&mut rt, 1.0 / 60.0, 30);
    let cpu_x0 = header_el(&rt, "cpu").rect[0];
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Right);
    assert!(header_el(&rt, "cpu").rect[0] < cpu_x0 - 40.0, "flat wide table scrolls right on Right key");
    assert!(rt.state.toggled.is_empty());
}

#[test]
fn nested_table_exposes_treegrid_levels_and_expanded_states() {
    let app = App::new(sample_roots(), &["g0", "sub"]);
    let rt = mount(app);

    let root_info = find_all(&rt, |e| e.key.as_deref() == Some("tbl")).remove(0);
    assert_eq!(root_info.role, "treegrid");

    let a11y = rt.accessibility_json();
    let tg = find_a11y(&a11y, "tbl").expect("treegrid node");
    assert_eq!(tg["role"], "tree-grid");

    let header = find_a11y(&a11y, "header").expect("header row");
    assert!(header["level"].is_null());
    assert!(!has_state(header, "expanded") && !has_state(header, "collapsed"));

    let g0 = find_a11y(&a11y, "g0").expect("g0 row");
    assert_eq!(g0["level"], 1);
    assert!(has_state(g0, "expanded") && !has_state(g0, "collapsed"));

    let sub = find_a11y(&a11y, "sub").expect("sub row");
    assert_eq!(sub["level"], 2);
    assert!(has_state(sub, "expanded") && !has_state(sub, "collapsed"));

    let vm_sub = find_a11y(&a11y, "vm-sub").expect("vm-sub row");
    assert_eq!(vm_sub["level"], 3);
    assert!(!has_state(vm_sub, "expanded") && !has_state(vm_sub, "collapsed"));

    let empty = find_a11y(&a11y, "empty").expect("empty closed group");
    assert_eq!(empty["level"], 1);
    assert!(has_state(empty, "collapsed") && !has_state(empty, "expanded"));

    let solo = find_a11y(&a11y, "solo").expect("solo leaf");
    assert_eq!(solo["level"], 1);
    assert!(!has_state(solo, "expanded") && !has_state(solo, "collapsed"));

    // Disclosure chevrons are decorative in the accessibility tree and do not pollute row names.
    assert!(find_a11y(g0, "chevron").is_none());
    assert_eq!(g0["name"], "Cluster Alpha 12 vCPU 48 GB");
}

#[test]
fn chevron_click_and_double_click_toggle_independently_of_select_and_open() {
    let mut rt = mount(App::new(sample_roots(), &[]));
    focus_table(&mut rt);

    // Single click on closed branch chevron fires on_toggle(true) only, keeping selection empty
    // and keeping keyboard focus on the table root.
    let chev = chevron_el(&rt, "g0", "name").expect("g0 chevron").rect;
    let (cx, cy) = center(chev);
    click_at(&mut rt, cx, cy, 1.0);
    settle(&mut rt, 1.0 / 60.0, 60);
    assert_eq!(rt.state.toggled, vec![("g0".into(), true)]);
    assert!(rt.state.selected.is_empty(), "chevron click must not fire on_select");
    assert!(rt.state.opened.is_empty(), "chevron click must not fire on_open");
    assert_eq!(rt.state.table.cursor(), None);
    let after_chev = rt.accessibility_json();
    assert!(has_state(find_a11y(&after_chev, "tbl").unwrap(), "focused"));

    // Rapid double click on the chevron toggles twice and NEVER fires on_open or on_select.
    let chev = chevron_el(&rt, "g0", "name").expect("g0 chevron").rect;
    let (cx, cy) = center(chev);
    click_at(&mut rt, cx, cy, 0.04);
    click_at(&mut rt, cx, cy, 0.04);
    settle(&mut rt, 1.0 / 60.0, 60);
    assert_eq!(
        rt.state.toggled,
        vec![("g0".into(), true), ("g0".into(), false), ("g0".into(), true)]
    );
    assert!(rt.state.selected.is_empty());
    assert!(rt.state.opened.is_empty());

    // Wait past double-click window, then click the branch's CPU cell: selects without toggling.
    rt.frame(1.0);
    let cpu_rect = row_cell_el(&rt, "g0", "cpu").rect;
    let (rx, ry) = center(cpu_rect);
    click_at(&mut rt, rx, ry, 1.0);
    settle(&mut rt, 1.0 / 60.0, 30);
    assert_eq!(rt.state.selected, vec!["g0"]);
    assert_eq!(rt.state.table.cursor(), Some("g0"));
    assert_eq!(rt.state.toggled.len(), 3, "row click must not toggle branch");

    // Double-click the branch's CPU cell: fires on_open without toggling.
    click_at(&mut rt, rx, ry, 0.04);
    click_at(&mut rt, rx, ry, 0.04);
    settle(&mut rt, 1.0 / 60.0, 30);
    assert_eq!(rt.state.opened, vec!["g0"]);
    assert_eq!(rt.state.toggled.len(), 3, "row double-click must not toggle branch");

    // Enter on the focused branch row fires on_open without toggling.
    focus_table(&mut rt);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.opened, vec!["g0", "g0"]);
    assert_eq!(rt.state.toggled.len(), 3);

    // Clicking the inert chevron spacer on a leaf selects the leaf and does not toggle.
    rt.frame(1.0);
    let leaf_chev = chevron_el(&rt, "solo", "name").expect("leaf chevron lane").rect;
    let (lx, ly) = center(leaf_chev);
    click_at(&mut rt, lx, ly, 1.0);
    settle(&mut rt, 1.0 / 60.0, 30);
    assert_eq!(rt.state.table.cursor(), Some("solo"));
    assert_eq!(rt.state.toggled.len(), 3);

    // Branch chevron without on_toggle still consumes clicks instead of selecting the row.
    let mut no_cb = App::new(sample_roots(), &[]);
    no_cb.attach_toggle = false;
    let mut rt2 = mount(no_cb);
    let chev2 = chevron_el(&rt2, "g0", "name").expect("g0 chevron").rect;
    let (x2, y2) = center(chev2);
    click_at(&mut rt2, x2, y2, 1.0);
    assert!(rt2.state.selected.is_empty());
    assert_eq!(rt2.state.table.cursor(), None);
}

#[test]
fn indent_steps_per_level_and_mirrors_in_rtl() {
    let mut app = App::new(sample_roots(), &["g0", "sub"]);
    app.tree_indent = Some(20.0);
    let rt = mount(app);

    let g0_x = chevron_el(&rt, "g0", "name").unwrap().rect[0];
    let solo_x = chevron_el(&rt, "solo", "name").unwrap().rect[0];
    let sub_x = chevron_el(&rt, "sub", "name").unwrap().rect[0];
    let vm_sub_x = chevron_el(&rt, "vm-sub", "name").unwrap().rect[0];

    assert!((g0_x - solo_x).abs() < 0.5, "depth-0 branch and leaf chevrons align: {g0_x} vs {solo_x}");
    assert!(((sub_x - g0_x) - 20.0).abs() < 0.5, "depth-1 indents by 20pt: {g0_x} -> {sub_x}");
    assert!(((vm_sub_x - g0_x) - 40.0).abs() < 0.5, "depth-2 indents by 40pt: {g0_x} -> {vm_sub_x}");

    // RTL flips indentation to step inward from the right edge.
    let mut rtl_app = App::new(sample_roots(), &["g0", "sub"]);
    rtl_app.tree_indent = Some(20.0);
    rtl_app.rtl = true;
    let rtl_rt = mount(rtl_app);

    let g0_rx = chevron_el(&rtl_rt, "g0", "name").unwrap().rect[0];
    let sub_rx = chevron_el(&rtl_rt, "sub", "name").unwrap().rect[0];
    let vm_sub_rx = chevron_el(&rtl_rt, "vm-sub", "name").unwrap().rect[0];
    assert!(
        ((g0_rx - sub_rx) - 20.0).abs() < 0.5,
        "RTL depth-1 shifts left by 20pt: {g0_rx} -> {sub_rx}"
    );
    assert!(
        ((g0_rx - vm_sub_rx) - 40.0).abs() < 0.5,
        "RTL depth-2 shifts left by 40pt: {g0_rx} -> {vm_sub_rx}"
    );
}

#[test]
fn keyboard_navigation_ltr_and_rtl_with_sideways_scroll_fallback() {
    let mut app = App::new(sample_roots(), &["empty"]);
    app.scroll_wide = true;
    app.extra_cols = 6;
    let mut rt = mount(app);
    focus_table(&mut rt);
    rt.update(|s, _| s.table.select("g0"));
    settle(&mut rt, 1.0 / 60.0, 30);

    let cpu_x0 = header_el(&rt, "cpu").rect[0];

    // Right on closed g0 expands g0 without scrolling horizontally.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.toggled, vec![("g0".into(), true)]);
    assert_eq!(rt.state.table.cursor(), Some("g0"));
    assert!((header_el(&rt, "cpu").rect[0] - cpu_x0).abs() < 0.5);

    // Right on open g0 moves to first visible child ("sub") without scrolling.
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.table.cursor(), Some("sub"));
    assert_eq!(rt.state.selected.last().map(String::as_str), Some("sub"));
    assert!((header_el(&rt, "cpu").rect[0] - cpu_x0).abs() < 0.5);

    // Right on closed "sub" expands it; second Right moves into leaf "vm-sub".
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.toggled.last(), Some(&("sub".into(), true)));
    press_key(&mut rt, Key::Right);
    assert_eq!(rt.state.table.cursor(), Some("vm-sub"));

    // Modified Shift+Right is ignored by tree nav and sideways scroll.
    rt.state.unhandled.clear();
    rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } });
    settle(&mut rt, 1.0 / 60.0, 20);
    assert_eq!(rt.state.table.cursor(), Some("vm-sub"));
    assert_eq!(rt.state.unhandled, vec![Key::Right]);

    // Plain Right on leaf "vm-sub" falls back to sideways scroll.
    press_key(&mut rt, Key::Right);
    press_key(&mut rt, Key::Right);
    let scrolled_x = header_el(&rt, "cpu").rect[0];
    assert!(scrolled_x < cpu_x0 - 40.0, "Right on leaf falls back to scroll: {cpu_x0} -> {scrolled_x}");

    // Left on leaf "vm-sub" jumps to parent "sub" without scrolling sideways.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.table.cursor(), Some("sub"));
    assert!((header_el(&rt, "cpu").rect[0] - scrolled_x).abs() < 0.5);

    // Left on open "sub" collapses it without scrolling sideways.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.toggled.last(), Some(&("sub".into(), false)));
    assert_eq!(rt.state.table.cursor(), Some("sub"));
    assert!((header_el(&rt, "cpu").rect[0] - scrolled_x).abs() < 0.5);

    // Left on now-closed "sub" jumps to parent "g0".
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.table.cursor(), Some("g0"));

    // Left on open "g0" collapses it.
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.toggled.last(), Some(&("g0".into(), false)));

    // Left on closed top-level "g0" (no parent) falls back to sideways scroll back toward start.
    press_key(&mut rt, Key::Left);
    press_key(&mut rt, Key::Left);
    assert!((header_el(&rt, "cpu").rect[0] - cpu_x0).abs() < 1.0, "Left on root closed branch scrolls back");

    // Right on empty open branch falls back to sideways scroll.
    rt.update(|s, _| s.table.select("empty"));
    settle(&mut rt, 1.0 / 60.0, 20);
    press_key(&mut rt, Key::Right);
    assert!(header_el(&rt, "cpu").rect[0] < cpu_x0 - 20.0, "Right on empty open branch scrolls sideways");

    // Explicit parent override jumps straight to the declared parent index.
    let mut custom = App::new(vec![], &[]);
    custom.visible = vec![
        FlatRow { id: "p0".into(), name: "P0".into(), cpu: "".into(), ram: "".into(), nesting: TableRowNesting::branch(0, true) },
        FlatRow { id: "mid".into(), name: "Mid".into(), cpu: "".into(), ram: "".into(), nesting: TableRowNesting::branch(1, true) },
        FlatRow { id: "leaf".into(), name: "Leaf".into(), cpu: "".into(), ram: "".into(), nesting: TableRowNesting::leaf(2).parent(0) },
    ];
    let mut rt_p = mount(custom);
    focus_table(&mut rt_p);
    rt_p.update(|s, _| s.table.select("leaf"));
    settle(&mut rt_p, 1.0 / 60.0, 20);
    press_key(&mut rt_p, Key::Left);
    assert_eq!(rt_p.state.table.cursor(), Some("p0"));

    // RTL: Left expands & enters first child; Right collapses & jumps to parent.
    let mut rtl = App::new(sample_roots(), &[]);
    rtl.rtl = true;
    let mut rt_rtl = mount(rtl);
    focus_table(&mut rt_rtl);
    rt_rtl.update(|s, _| s.table.select("g0"));
    settle(&mut rt_rtl, 1.0 / 60.0, 20);
    press_key(&mut rt_rtl, Key::Left);
    assert_eq!(rt_rtl.state.toggled, vec![("g0".into(), true)]);
    press_key(&mut rt_rtl, Key::Left);
    assert_eq!(rt_rtl.state.table.cursor(), Some("sub"));
    press_key(&mut rt_rtl, Key::Right);
    assert_eq!(rt_rtl.state.table.cursor(), Some("g0"));
    press_key(&mut rt_rtl, Key::Right);
    assert_eq!(rt_rtl.state.toggled, vec![("g0".into(), true), ("g0".into(), false)]);
}

#[test]
fn group_rows_align_column_totals_and_span_columns_sets_column_span() {
    let roots = vec![
        Node::group("totals", "Cluster Totals", "16 vCPU", "64 GB", vec![Node::leaf("vm1", "app-1", "8 vCPU", "32 GB")]),
        Node::spanned_group("banner", "Full-Width Group Header (2 nodes)", vec![Node::leaf("vm2", "app-2", "8 vCPU", "32 GB")]),
    ];
    let mut rt = mount(App::new(roots, &["totals", "banner"]));

    // Normal group row preserves per-column cells aligned with column headers.
    for col_id in ["name", "cpu", "ram"] {
        let h = header_el(&rt, col_id).rect;
        let c = row_cell_el(&rt, "totals", col_id).rect;
        assert!(
            (c[0] - h[0]).abs() < 0.5 && (c[2] - h[2]).abs() < 0.5,
            "group total cell {col_id} ({c:?}) aligns under header ({h:?})"
        );
    }

    // Spanned group row renders one full-width gridcell with columnSpan == 3.
    let banner_row = row_el(&rt, "banner");
    let banner_cells = find_all(&rt, |e| e.role == "gridcell" && e.path.starts_with(&format!("{}/", banner_row.path)));
    assert_eq!(banner_cells.len(), 1, "spanned row mounts a single gridcell");
    assert!((banner_cells[0].rect[2] - banner_row.rect[2]).abs() < 0.5, "spanned cell fills row width");

    let a11y = rt.accessibility_json();
    let banner_a11y = find_a11y(&a11y, "banner").expect("banner row");
    assert_eq!(banner_a11y["level"], 1);
    assert!(has_state(banner_a11y, "expanded"));
    let banner_cell_a11y = find_a11y(banner_a11y, "name").expect("spanned cell");
    assert_eq!(banner_cell_a11y["columnSpan"], 3);

    // Clicking the spanned group row's chevron toggles it without selecting it.
    let chev = chevron_el(&rt, "banner", "name").expect("spanned chevron").rect;
    let (cx, cy) = center(chev);
    click_at(&mut rt, cx, cy, 1.0);
    settle(&mut rt, 1.0 / 60.0, 40);
    assert_eq!(rt.state.toggled, vec![("banner".into(), false)]);
    assert!(rt.state.selected.is_empty());

    // Hiding a column updates columnSpan to match remaining visible columns (2).
    rt.update(|s, _| s.table.hide_column("ram"));
    settle(&mut rt, 1.0 / 60.0, 30);
    let a11y2 = rt.accessibility_json();
    let banner_cell_a11y2 = find_a11y(find_a11y(&a11y2, "banner").unwrap(), "name").unwrap();
    assert_eq!(banner_cell_a11y2["columnSpan"], 2);

    // Spanned row with scroll_wide + virtual_columns + frozen_columns carries columnIndex 1 and full span.
    let mut wide = App::new(
        vec![Node::spanned_group("sp", "Wide Banner", vec![Node::leaf("l", "vm", "1", "2")])],
        &["sp"],
    );
    wide.scroll_wide = true;
    wide.virtual_columns = true;
    wide.frozen_columns = 1;
    wide.extra_cols = 4; // total 7 columns
    let rt_w = mount(wide);
    let w_a11y = rt_w.accessibility_json();
    let sp_a11y = find_a11y(&w_a11y, "sp").unwrap();
    let sp_cell = find_a11y(sp_a11y, "name").unwrap();
    assert_eq!(sp_cell["columnIndex"], 1);
    assert_eq!(sp_cell["columnSpan"], 7);
}

#[test]
fn custom_tree_column_follows_reorder_and_falls_back_when_hidden() {
    let mut app = App::new(sample_roots(), &["g0"]);
    app.tree_column = Some("cpu".into());
    let mut rt = mount(app);

    assert!(chevron_el(&rt, "g0", "name").is_none());
    assert!(chevron_el(&rt, "g0", "cpu").is_some(), "chevron renders in chosen tree_column");

    // Reordering columns moves the chevron along with "cpu".
    rt.update(|s, _| s.table.set_column_order(["ram", "name", "cpu"]));
    settle(&mut rt, 1.0 / 60.0, 30);
    assert!(chevron_el(&rt, "g0", "cpu").is_some(), "chevron stays in cpu after reorder");
    assert!(chevron_el(&rt, "g0", "ram").is_none());

    // Hiding the chosen tree_column falls back to the first visible column ("ram").
    rt.update(|s, _| s.table.hide_column("cpu"));
    settle(&mut rt, 1.0 / 60.0, 30);
    assert!(chevron_el(&rt, "g0", "ram").is_some(), "hidden tree_column falls back to first visible column");
}

#[test]
fn virtualized_nested_table_mounts_only_visible_rows_and_navigates_large_tree() {
    let roots: Vec<Node> = (0..200)
        .map(|g| {
            let kids = (0..9)
                .map(|c| Node::leaf(&format!("g{g}-c{c}"), &format!("vm-{g}-{c}"), "2 vCPU", "8 GB"))
                .collect();
            Node::group(&format!("g{g}"), &format!("Cluster {g}"), "18 vCPU", "72 GB", kids)
        })
        .collect();
    let open_ids: Vec<String> = (0..200).map(|g| format!("g{g}")).collect();
    let open_refs: Vec<&str> = open_ids.iter().map(String::as_str).collect();
    let mut rt = mount(App::new(roots, &open_refs));
    assert_eq!(rt.state.visible.len(), 2000);

    let mounted_rows = find_all(&rt, |e| e.role == "row" && e.key.as_deref() != Some("header"));
    assert!(
        mounted_rows.len() < 100,
        "virtual_rows should mount only the visible window, got {}",
        mounted_rows.len()
    );

    // Jump to the end (g199-c8) and press Left -> jumps to parent g199, then collapses g199.
    focus_table(&mut rt);
    press_key(&mut rt, Key::End);
    assert_eq!(rt.state.table.cursor(), Some("g199-c8"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.table.cursor(), Some("g199"));
    press_key(&mut rt, Key::Left);
    assert_eq!(rt.state.toggled, vec![("g199".into(), false)]);
    assert_eq!(rt.state.visible.len(), 1991);
}
