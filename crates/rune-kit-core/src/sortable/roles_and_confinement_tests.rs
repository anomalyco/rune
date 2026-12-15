//! Headless runtime and accessibility-tree tests for [`SortableItemRole`] (host-owned item roles
//! inside `menu` / `listbox` widgets) and group confinement ([`SortableList::cross_group`],
//! [`SortableGroup::locked`], and [`SortableList::can_move`]).

use std::borrow::Cow;
use std::collections::HashMap;

use rune::accesskit::{Node, NodeId, Role};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row, text};

use super::*;
use crate::Kit;

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
        .rect
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn drag_between<S: 'static>(rt: &mut Runtime<S>, from: [f32; 2], to: [f32; 2]) {
    rt.pointer_move(from[0], from[1]);
    rt.pointer_down(from[0], from[1]);
    step_frames(rt, 1);
    let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
    rt.pointer_move(mid[0], mid[1]);
    step_frames(rt, 1);
    rt.pointer_move(to[0], to[1]);
    step_frames(rt, 1);
    rt.pointer_up(to[0], to[1]);
    step_frames(rt, 2);
}

fn a11y_map<S: 'static>(rt: &Runtime<S>) -> HashMap<NodeId, Node> {
    rt.accessibility_tree().nodes.into_iter().collect()
}

fn find_a11y<'a>(nodes: &'a HashMap<NodeId, Node>, role: Role, label: &str) -> (NodeId, &'a Node) {
    nodes
        .iter()
        .find(|(_, n)| n.role() == role && n.label() == Some(label))
        .map(|(&id, n)| (id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node role={role:?} label={label:?}"))
}

fn a11y_actions_by_label<S: 'static>(rt: &Runtime<S>, label: &str) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .find(|(_, n)| n.label() == Some(label))
        .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
        .unwrap_or_default()
}

fn alt_key(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods { alt: true, ..Mods::default() } }
}

// ---------------------------------------------------------------------------
// 1. Host-role Menu (flat & grouped, handle-less & with_handle)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct MenuRow {
    id: String,
    label: String,
    checked: bool,
    explicit_host_label: bool,
}

struct MenuHostApp {
    rows: Vec<MenuRow>,
    grouped: bool,
    use_handle: bool,
    with_item_on_press: bool,
    sortable: SortableState,
    host_keys_seen: usize,
    host_presses: usize,
    item_presses: usize,
}

fn menu_host_view(s: &MenuHostApp, _: &mut Cx<MenuHostApp>) -> El {
    let k = Kit::neutral(true);
    let build_item = |r: &MenuRow| {
        let id = r.id.clone();
        let label = r.label.clone();
        let checked = r.checked;
        let explicit = r.explicit_host_label;
        let mut item = if s.use_handle {
            let (row_id, row_label) = (id.clone(), label.clone());
            SortableItem::with_handle(id, label, move |handle| {
                let mut content = row()
                    .key(format!("mi-{row_id}"))
                    .role("menuitemcheckbox")
                    .checked(checked)
                    .focusable(true)
                    .w_full()
                    .h(28.0)
                    .on_press(|s: &mut MenuHostApp| s.host_presses += 1)
                    .child(text(&row_label))
                    .child(
                        handle.bind(el().key(format!("h-{row_id}")).label(format!("Reorder {row_label}")).size(16.0, 16.0)),
                    );
                if explicit {
                    content = content.label(row_label.clone());
                }
                content
            })
        } else {
            let mut content = row()
                .key(format!("mi-{id}"))
                .role("menuitemcheckbox")
                .checked(checked)
                .focusable(true)
                .w_full()
                .h(28.0)
                .on_press(|s: &mut MenuHostApp| s.host_presses += 1)
                .on_key(|s: &mut MenuHostApp, ev: &KeyEvent, _| {
                    if matches!(&ev.key, Key::Text(t) if t == "x") {
                        s.host_keys_seen += 1;
                        return true;
                    }
                    false
                })
                .child(text(&label));
            if explicit {
                content = content.label(label.clone());
            }
            SortableItem::new(&id, &label, content)
        };
        if s.with_item_on_press {
            item = item.on_press(|s: &mut MenuHostApp| s.item_presses += 1);
        }
        item
    };

    let mut list = SortableList::new("menu-sort")
        .item_role(SortableItemRole::Host)
        .keyboard_mode(SortableKeyboardMode::AltArrowsOnly)
        .state(&s.sortable, |s: &mut MenuHostApp| &mut s.sortable)
        .on_move_tx(|s: &mut MenuHostApp, mv, tx| {
            let item = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, item);
            tx.instant();
        });

    if s.grouped {
        let g1 = SortableGroup::new("pinned", "Pinned").items(s.rows[..2].iter().map(build_item));
        let g2 = SortableGroup::new("other", "Other").items(s.rows[2..].iter().map(build_item));
        list = list.groups([g1, g2]);
    } else {
        list = list.items(s.rows.iter().map(build_item));
    }

    col()
        .key("menu-root")
        .role("menu")
        .label("Display options")
        .size(260.0, 220.0)
        .child(list.build(&k))
}

#[test]
fn host_role_menu_flat_and_grouped_preserves_direct_edges_and_focus() {
    let make_rows = || {
        vec![
            MenuRow { id: "a".into(), label: "Alpha".into(), checked: true, explicit_host_label: true },
            MenuRow { id: "b".into(), label: "Beta".into(), checked: false, explicit_host_label: false },
            MenuRow { id: "c".into(), label: "Gamma".into(), checked: true, explicit_host_label: true },
        ]
    };

    for use_handle in [false, true] {
        let app = MenuHostApp {
            rows: make_rows(),
            grouped: false,
            use_handle,
            with_item_on_press: use_handle,
            sortable: SortableState::new(),
            host_keys_seen: 0,
            host_presses: 0,
            item_presses: 0,
        };
        let mut rt = Runtime::new(app, menu_host_view, (260.0, 220.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        // Internal wrappers carry role("none") and slots are never focusable.
        let elems = rt.elements();
        for key in ["menu-sort", "menu-sort-body", "menu-sort-item-a", "menu-sort-item-b"] {
            let el_info = elems.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}"));
            assert_eq!(el_info.role, "none", "wrapper {key} must be role(\"none\") (handle={use_handle})");
            assert!(!el_info.focusable, "wrapper {key} must not be focusable (handle={use_handle})");
        }
        assert!(
            elems.iter().filter(|e| e.key.as_deref() == Some("inner")).all(|e| e.role == "none"),
            "inner wrappers must carry role(\"none\") (handle={use_handle})"
        );
        let mi_a = elems.iter().find(|e| e.key.as_deref() == Some("mi-a")).unwrap();
        assert_eq!(mi_a.role, "menuitemcheckbox");
        assert_eq!(mi_a.accessible_name.as_deref(), Some("Alpha"));

        // AccessKit: Menu -> MenuItemCheckBox directly, with no List/ListItem or wrapper Group.
        let nodes = a11y_map(&rt);
        assert!(!nodes.values().any(|n| matches!(n.role(), Role::List | Role::ListItem)));
        let (_, menu) = find_a11y(&nodes, Role::Menu, "Display options");
        assert_eq!(menu.size_of_set(), Some(3));
        for (idx, lbl) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
            let (id, node) = find_a11y(&nodes, Role::MenuItemCheckBox, lbl);
            assert!(
                menu.children().contains(&id),
                "Menu must directly contain MenuItemCheckBox {lbl:?} (handle={use_handle})"
            );
            assert_eq!(node.position_in_set(), Some(idx));
            assert_eq!(node.label(), Some(*lbl), "accessible name must not duplicate");
        }

        if !use_handle {
            assert_eq!(a11y_actions_by_label(&rt, "Alpha"), vec!["Move down"]);
            assert_eq!(a11y_actions_by_label(&rt, "Beta"), vec!["Move up", "Move down"]);
            assert_eq!(a11y_actions_by_label(&rt, "Gamma"), vec!["Move up"]);

            // Focus mi-a via Tab, verify host on_key survives chain_on_key, then Alt+Down moves and keeps focus.
            rt.key(KeyEvent::from(Key::Tab));
            step_frames(&mut rt, 1);
            assert_eq!(focused_key(&rt).as_deref(), Some("mi-a"));

            rt.key(KeyEvent::from(Key::Text("x".into())));
            step_frames(&mut rt, 1);
            assert_eq!(rt.state.host_keys_seen, 1, "host row on_key must stay intact via chain_on_key");

            rt.key(alt_key(Key::Down));
            step_frames(&mut rt, 3);
            let ids: Vec<&str> = rt.state.rows.iter().map(|r| r.id.as_str()).collect();
            assert_eq!(ids, vec!["b", "a", "c"]);
            assert_eq!(focused_key(&rt).as_deref(), Some("mi-a"), "focus must stay on host row after Alt+Down");
        } else {
            // With handle: custom actions live on handles, never on menuitemcheckbox or slot; chained on_press runs both.
            assert!(a11y_actions_by_label(&rt, "Alpha").is_empty());
            assert_eq!(a11y_actions_by_label(&rt, "Reorder Alpha"), vec!["Move down"]);
            assert_eq!(a11y_actions_by_label(&rt, "Reorder Beta"), vec!["Move up", "Move down"]);
            assert_eq!(a11y_actions_by_label(&rt, "Reorder Gamma"), vec!["Move up"]);

            let r = rect_of(&rt, "mi-a");
            rt.pointer_move(r[0] + 6.0, r[1] + 10.0);
            rt.pointer_down(r[0] + 6.0, r[1] + 10.0);
            rt.pointer_up(r[0] + 6.0, r[1] + 10.0);
            step_frames(&mut rt, 1);
            assert_eq!(rt.state.host_presses, 1, "host on_press must still run");
            assert_eq!(rt.state.item_presses, 1, "SortableItem::on_press must chain onto host content");
        }
    }

    // Grouped Menu: Menu -> Group -> MenuItemCheckBox direct edges.
    let grouped_app = MenuHostApp {
        rows: make_rows(),
        grouped: true,
        use_handle: false,
        with_item_on_press: false,
        sortable: SortableState::new(),
        host_keys_seen: 0,
        host_presses: 0,
        item_presses: 0,
    };
    let mut grt = Runtime::new(grouped_app, menu_host_view, (260.0, 260.0), Env::new(true, 1.0));
    step_frames(&mut grt, 2);
    let gnodes = a11y_map(&grt);
    let (_, gmenu) = find_a11y(&gnodes, Role::Menu, "Display options");
    let (pinned_id, pinned) = find_a11y(&gnodes, Role::Group, "Pinned");
    let (other_id, other) = find_a11y(&gnodes, Role::Group, "Other");
    assert!(gmenu.children().contains(&pinned_id));
    assert!(gmenu.children().contains(&other_id));
    assert_eq!(pinned.size_of_set(), Some(2));
    assert_eq!(other.size_of_set(), Some(1));
    let (a_id, a_node) = find_a11y(&gnodes, Role::MenuItemCheckBox, "Alpha");
    let (b_id, b_node) = find_a11y(&gnodes, Role::MenuItemCheckBox, "Beta");
    let (c_id, c_node) = find_a11y(&gnodes, Role::MenuItemCheckBox, "Gamma");
    assert!(pinned.children().contains(&a_id) && pinned.children().contains(&b_id));
    assert!(other.children().contains(&c_id));
    assert_eq!(a_node.position_in_set(), Some(0));
    assert_eq!(b_node.position_in_set(), Some(1));
    assert_eq!(c_node.position_in_set(), Some(0));
}

// ---------------------------------------------------------------------------
// 2. Host-role ListBox (eager + virtual_rows, handle + handle-less)
// ---------------------------------------------------------------------------

struct ListBoxHostApp {
    rows: Vec<(String, String)>,
    version: u64,
    use_virtual: bool,
    use_handle: bool,
    keyboard_mode: SortableKeyboardMode,
    block_move: bool,
    use_can_move: bool,
    sortable: SortableState,
}

fn listbox_host_view(s: &ListBoxHostApp, _: &mut Cx<ListBoxHostApp>) -> El {
    let k = Kit::neutral(true);
    let use_handle = s.use_handle;
    let make_item = move |id: &str, label: &str, idx: usize| {
        let id_s = id.to_owned();
        let lbl_s = label.to_owned();
        let host_selected = idx == 1;
        if use_handle {
            SortableItem::with_handle(id, label, move |handle| {
                row()
                    .key(format!("opt-{id_s}"))
                    .role("option")
                    .focusable(true)
                    .focus_selected(host_selected)
                    .w_full()
                    .h(28.0)
                    .child(text(&lbl_s))
                    .child(handle.bind(el().key(format!("h-{id_s}")).label(format!("Move {lbl_s}")).size(16.0, 16.0)))
            })
        } else {
            SortableItem::new(
                id,
                label,
                row()
                    .key(format!("opt-{id_s}"))
                    .role("option")
                    .focusable(true)
                    .focus_selected(host_selected)
                    .w_full()
                    .h(28.0)
                    .child(text(&lbl_s)),
            )
        }
    };

    let mut list = SortableList::new("lb-sort")
        .item_role(SortableItemRole::Host)
        .keyboard_mode(s.keyboard_mode)
        .state(&s.sortable, |s: &mut ListBoxHostApp| &mut s.sortable)
        .on_move_tx(|s: &mut ListBoxHostApp, mv, tx| {
            let item = s.rows.remove(mv.from_index);
            s.rows.insert(mv.to_index, item);
            s.version += 1;
            tx.instant();
        });
    if s.use_can_move {
        list = list.can_move(|s: &ListBoxHostApp, _, _| !s.block_move);
    }

    if s.use_virtual {
        list = list.virtual_rows_version(s.version).virtual_rows(
            s.rows.len(),
            28.0,
            |s: &ListBoxHostApp, i| Cow::Borrowed(s.rows[i].0.as_str()),
            move |s: &ListBoxHostApp, i| make_item(&s.rows[i].0, &s.rows[i].1, i),
        );
    } else {
        list = list.items(s.rows.iter().enumerate().map(|(i, (id, lbl))| make_item(id, lbl, i)));
    }

    col().key("lb-root").role("listbox").label("Columns").size(260.0, 200.0).child(list.build(&k))
}

#[test]
fn host_role_listbox_eager_and_virtual_preserves_edges_and_alt_arrow_focus() {
    for (use_virtual, use_handle) in [(false, false), (false, true), (true, false), (true, true)] {
        let app = ListBoxHostApp {
            rows: vec![
                ("c1".into(), "Name".into()),
                ("c2".into(), "Size".into()),
                ("c3".into(), "Date".into()),
            ],
            version: 0,
            use_virtual,
            use_handle,
            keyboard_mode: SortableKeyboardMode::AltArrowsOnly,
            block_move: false,
            use_can_move: false,
            sortable: SortableState::new(),
        };
        let mut rt = Runtime::new(app, listbox_host_view, (260.0, 200.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let nodes = a11y_map(&rt);
        assert!(
            !nodes.values().any(|n| matches!(n.role(), Role::List | Role::ListItem)),
            "virtual={use_virtual} handle={use_handle}"
        );
        let (_, lb) = find_a11y(&nodes, Role::ListBox, "Columns");
        assert_eq!(lb.size_of_set(), Some(3), "virtual={use_virtual} handle={use_handle}");
        for (idx, lbl) in ["Name", "Size", "Date"].iter().enumerate() {
            let (id, opt) = find_a11y(&nodes, Role::ListBoxOption, lbl);
            assert!(
                lb.children().contains(&id),
                "ListBox must directly own ListBoxOption {lbl:?} (virtual={use_virtual} handle={use_handle})"
            );
            assert_eq!(opt.position_in_set(), Some(idx));
            // Host row's own focus_selected(true) on idx==1 must not be clobbered by item.selected == false.
            if idx == 1 {
                assert_eq!(opt.is_selected(), Some(true), "host focus_selected must survive");
            }
        }

        // Focus target and verify Alt+ArrowDown moves row and retains focus on that exact element.
        rt.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt, 1);
        let target_key = if use_handle {
            // Tab 1 lands on opt-c1, Tab 2 lands on h-c1.
            rt.key(KeyEvent::from(Key::Tab));
            step_frames(&mut rt, 1);
            "h-c1"
        } else {
            "opt-c1"
        };
        assert_eq!(focused_key(&rt).as_deref(), Some(target_key));

        rt.key(alt_key(Key::Down));
        step_frames(&mut rt, 3);
        let ids: Vec<&str> = rt.state.rows.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["c2", "c1", "c3"], "virtual={use_virtual} handle={use_handle}");
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(target_key),
            "focus must stay on moved target (virtual={use_virtual} handle={use_handle})"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Custom item_role & .tree(true/false) backwards compatibility
// ---------------------------------------------------------------------------

#[test]
fn custom_item_role_and_tree_compat() {
    struct CompatApp {
        mode: u8,
        sortable: SortableState,
    }
    fn view(s: &CompatApp, _: &mut Cx<CompatApp>) -> El {
        let k = Kit::neutral(true);
        let base = SortableList::new("compat")
            .label("Items")
            .state(&s.sortable, |s: &mut CompatApp| &mut s.sortable);
        let built = match s.mode {
            0 => base
                .item_role(SortableItemRole::Custom { container: Some("listbox"), item: Some("option") })
                .items([
                    SortableItem::new("a", "One", el().w_full().h(24.0).child(text("One"))),
                    SortableItem::new("b", "Two", el().w_full().h(24.0).child(text("Two"))),
                ])
                .build(&k),
            1 => base
                .item_role(SortableItemRole::Custom { container: Some("menu"), item: None })
                .items([SortableItem::new(
                    "a",
                    "Toggle",
                    row().key("m-a").role("menuitemcheckbox").w_full().h(24.0).child(text("Toggle")),
                )])
                .build(&k),
            _ => base
                .tree(true)
                .items([SortableItem::new("a", "Root", el().w_full().h(24.0).child(text("Root"))).level(1)])
                .build(&k),
        };
        col().size(220.0, 140.0).child(built)
    }

    // Custom(Some("listbox"), Some("option")) -> direct ListBox -> ListBoxOption.
    let mut rt = Runtime::new(CompatApp { mode: 0, sortable: SortableState::new() }, view, (220.0, 140.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);
    let nodes = a11y_map(&rt);
    let (_, lb) = find_a11y(&nodes, Role::ListBox, "Items");
    let (one_id, _) = find_a11y(&nodes, Role::ListBoxOption, "One");
    let (two_id, _) = find_a11y(&nodes, Role::ListBoxOption, "Two");
    assert!(lb.children().contains(&one_id) && lb.children().contains(&two_id));

    // Custom(Some("menu"), None) -> Menu -> MenuItemCheckBox with host row owning role.
    rt.update(|s, _| s.mode = 1);
    step_frames(&mut rt, 2);
    let nodes = a11y_map(&rt);
    let (_, menu) = find_a11y(&nodes, Role::Menu, "Items");
    let (toggle_id, _) = find_a11y(&nodes, Role::MenuItemCheckBox, "Toggle");
    assert!(menu.children().contains(&toggle_id));

    // .tree(true) remains compatible with SortableItemRole::Tree.
    rt.update(|s, _| s.mode = 2);
    step_frames(&mut rt, 2);
    let nodes = a11y_map(&rt);
    let _ = find_a11y(&nodes, Role::Tree, "Items");
    let _ = find_a11y(&nodes, Role::TreeItem, "Root");
}

// ---------------------------------------------------------------------------
// 4-7. Group confinement: cross_group(false), locked(true), can_move, multi-select
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CItem {
    id: String,
    label: String,
    selected: bool,
}

#[derive(Clone)]
struct CGroup {
    id: String,
    label: String,
    locked: bool,
    items: Vec<CItem>,
}

struct ConfineApp {
    groups: Vec<CGroup>,
    cross_group: bool,
    block_group_b: bool,
    use_can_move: bool,
    allow_drop_onto: bool,
    use_multi: bool,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    multi_moves: Vec<SortableMultiMove>,
    drops_onto: Vec<SortableDropOnto>,
}

impl ConfineApp {
    fn ids(&self, gid: &str) -> Vec<&str> {
        self.groups
            .iter()
            .find(|g| g.id == gid)
            .map(|g| g.items.iter().map(|i| i.id.as_str()).collect())
            .unwrap_or_default()
    }

    fn apply_single(&mut self, mv: SortableMove) {
        self.moves.push(mv.clone());
        let src = self.groups.iter_mut().find(|g| g.id.as_str() == mv.from_group.as_deref().unwrap()).unwrap();
        let item = src.items.remove(mv.from_index);
        let dst = self.groups.iter_mut().find(|g| g.id.as_str() == mv.to_group.as_deref().unwrap()).unwrap();
        dst.items.insert(mv.to_index, item);
    }

    fn apply_multi(&mut self, mv: SortableMultiMove) {
        self.multi_moves.push(mv.clone());
        let mut pulled = Vec::new();
        for id in &mv.item_ids {
            for g in &mut self.groups {
                if let Some(pos) = g.items.iter().position(|it| &it.id == id) {
                    pulled.push(g.items.remove(pos));
                    break;
                }
            }
        }
        let dst = self.groups.iter_mut().find(|g| g.id.as_str() == mv.to_group.as_deref().unwrap()).unwrap();
        let at = mv.to_index.min(dst.items.len());
        for (i, item) in pulled.into_iter().enumerate() {
            dst.items.insert(at + i, item);
        }
    }
}

fn confine_view(s: &ConfineApp, _: &mut Cx<ConfineApp>) -> El {
    let k = Kit::neutral(true);
    let groups = s.groups.iter().map(|g| {
        SortableGroup::new(&g.id, &g.label).locked(g.locked).items(g.items.iter().map(|it| {
            SortableItem::new(&it.id, &it.label, el().w_full().h(28.0).child(text(&it.label))).selected(it.selected)
        }))
    });
    let mut list = SortableList::new("conf")
        .groups(groups)
        .cross_group(s.cross_group)
        .allow_drop_onto(s.allow_drop_onto)
        .gap(4.0)
        .group_gap(12.0)
        .state(&s.sortable, |s: &mut ConfineApp| &mut s.sortable)
        .on_drop_onto(|s: &mut ConfineApp, onto| s.drops_onto.push(onto));
    if s.use_can_move {
        list = list.can_move(|s: &ConfineApp, _ids, to_group| !(s.block_group_b && to_group == Some("b")));
    }
    if s.use_multi {
        list = list.on_move_multi_tx(|s: &mut ConfineApp, mv, tx| {
            s.apply_multi(mv);
            tx.instant();
        });
    } else {
        list = list.on_move_tx(|s: &mut ConfineApp, mv, tx| {
            s.apply_single(mv);
            tx.instant();
        });
    }
    col().size(260.0, 420.0).child(list.build_for(s, &k))
}

fn two_group_app(cross_group: bool) -> ConfineApp {
    ConfineApp {
        groups: vec![
            CGroup {
                id: "a".into(),
                label: "Group A".into(),
                locked: false,
                items: vec![
                    CItem { id: "a1".into(), label: "A1".into(), selected: false },
                    CItem { id: "a2".into(), label: "A2".into(), selected: false },
                ],
            },
            CGroup {
                id: "b".into(),
                label: "Group B".into(),
                locked: false,
                items: vec![
                    CItem { id: "b1".into(), label: "B1".into(), selected: false },
                    CItem { id: "b2".into(), label: "B2".into(), selected: false },
                ],
            },
        ],
        cross_group,
        block_group_b: false,
        use_can_move: false,
        allow_drop_onto: false,
        use_multi: false,
        sortable: SortableState::new(),
        moves: Vec::new(),
        multi_moves: Vec::new(),
        drops_onto: Vec::new(),
    }
}

#[test]
fn cross_group_false_confines_pointer_keyboard_and_a11y_actions() {
    let mut rt = Runtime::new(two_group_app(false), confine_view, (260.0, 420.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Boundary AccessKit actions are omitted across confined groups.
    assert_eq!(a11y_actions_by_label(&rt, "A1"), vec!["Move down"]);
    assert_eq!(a11y_actions_by_label(&rt, "A2"), vec!["Move up"]);
    assert_eq!(a11y_actions_by_label(&rt, "B1"), vec!["Move down"]);
    assert_eq!(a11y_actions_by_label(&rt, "B2"), vec!["Move up"]);

    // Pointer overshoot into Group B clamps to bottom edge of Group A with no Group B highlight.
    let ra1 = rect_of(&rt, &item_key("conf", "a1"));
    let rb2 = rect_of(&rt, &item_key("conf", "b2"));
    let cx = ra1[0] + 40.0;
    rt.pointer_move(cx, ra1[1] + 14.0);
    rt.pointer_down(cx, ra1[1] + 14.0);
    step_frames(&mut rt, 1);
    rt.pointer_move(cx, rb2[1] + 14.0);
    step_frames(&mut rt, 1);
    let target = rt.state.sortable.target().expect("clamped target in group A");
    assert_eq!(target.group.as_deref(), Some("a"));
    assert_eq!(target.index, 1);
    assert!(!target.on_header);
    rt.pointer_up(cx, rb2[1] + 14.0);
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    // Keyboard lift + End / ArrowDown on a1 (at bottom of A) and Alt+Down cannot enter Group B.
    rt.update(|_, tx| tx.focus(item_key("conf", "a1"), true));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("conf", "a1").as_str()));

    rt.key(alt_key(Key::Down));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::End));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.target().and_then(|t| t.group.as_deref()), Some("a"));
    rt.key(KeyEvent::from(Key::Home));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.target().map(|t| (t.group.as_deref(), t.index)), Some((Some("a"), 0)));
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("a"), vec!["a1", "a2"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);
}

#[test]
fn locked_group_confines_exit_and_entry_while_unlocked_groups_transfer() {
    let mut app = two_group_app(true);
    app.groups[0].locked = true;
    app.groups.push(CGroup {
        id: "c".into(),
        label: "Group C".into(),
        locked: false,
        items: vec![
            CItem { id: "c1".into(), label: "C1".into(), selected: false },
            CItem { id: "c2".into(), label: "C2".into(), selected: false },
        ],
    });
    let mut rt = Runtime::new(app, confine_view, (260.0, 420.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Locked A cannot exit; unlocked B cannot enter A but CAN enter unlocked C.
    assert_eq!(a11y_actions_by_label(&rt, "A2"), vec!["Move up"]);
    assert_eq!(a11y_actions_by_label(&rt, "B1"), vec!["Move down"]);
    assert_eq!(a11y_actions_by_label(&rt, "B2"), vec!["Move up", "Move down"]);
    assert_eq!(a11y_actions_by_label(&rt, "C1"), vec!["Move up", "Move down"]);

    // Dragging a1 down into B clamps inside locked A.
    let ra1 = rect_of(&rt, &item_key("conf", "a1"));
    let rb2 = rect_of(&rt, &item_key("conf", "b2"));
    drag_between(&mut rt, [ra1[0] + 40.0, ra1[1] + 14.0], [rb2[0] + 40.0, rb2[1] + 14.0]);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    // Dragging b1 up into locked A clamps to top of B (no-op).
    let rb1 = rect_of(&rt, &item_key("conf", "b1"));
    let ra2 = rect_of(&rt, &item_key("conf", "a2"));
    drag_between(&mut rt, [rb1[0] + 40.0, rb1[1] + 14.0], [ra2[0] + 40.0, ra2[1] + 14.0]);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    // Dragging b1 down into unlocked C succeeds!
    let rc2 = rect_of(&rt, &item_key("conf", "c2"));
    drag_between(&mut rt, [rb1[0] + 40.0, rb1[1] + 14.0], [rc2[0] + 40.0, rc2[1] + 24.0]);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b2"]);
    assert_eq!(rt.state.ids("c"), vec!["c1", "c2", "b1"]);
}

#[test]
fn can_move_dynamic_predicate_clamps_pointer_drop_onto_and_keyboard() {
    let mut app = two_group_app(true);
    app.use_can_move = true;
    app.block_group_b = true;
    app.allow_drop_onto = true;
    let mut rt = Runtime::new(app, confine_view, (260.0, 420.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Dragging a1 over the middle band of b1 while block_group_b=true must NOT target drop-onto or Group B.
    let ra1 = rect_of(&rt, &item_key("conf", "a1"));
    let rb1 = rect_of(&rt, &item_key("conf", "b1"));
    let cx = ra1[0] + 40.0;
    rt.pointer_move(cx, ra1[1] + 14.0);
    rt.pointer_down(cx, ra1[1] + 14.0);
    step_frames(&mut rt, 1);
    rt.pointer_move(cx, rb1[1] + rb1[3] * 0.5);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.drop_onto_target(), None, "disallowed group must block drop-onto");
    assert_eq!(rt.state.sortable.target().and_then(|t| t.group.as_deref()), Some("a"));
    rt.pointer_up(cx, rb1[1] + rb1[3] * 0.5);
    step_frames(&mut rt, 2);
    assert!(rt.state.drops_onto.is_empty());
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    // Dynamic can_move omits forbidden boundary AccessKit actions at build time (build_for).
    assert_eq!(a11y_actions_by_label(&rt, "A1"), vec!["Move up"], "A1 at bottom of A must omit Move down while B is blocked");
    assert_eq!(a11y_actions_by_label(&rt, "B1"), vec!["Move up"], "B1 must omit Move down while B is blocked");

    // Alt+Down on a1 (at end of A) is blocked while block_group_b=true, then succeeds once unblocked.
    rt.update(|_, tx| tx.focus(item_key("conf", "a1"), true));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some(item_key("conf", "a1").as_str()));
    rt.key(alt_key(Key::Down));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"]);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    // Unblocking B restores A1's Move down action; lifting into B then re-blocking before Enter rejects commit!
    rt.update(|s, _| s.block_group_b = false);
    step_frames(&mut rt, 1);
    assert_eq!(a11y_actions_by_label(&rt, "A1"), vec!["Move up", "Move down"]);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Down));
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.target().and_then(|t| t.group.as_deref()), Some("b"));
    rt.update(|s, _| s.block_group_b = true);
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(rt.state.ids("a"), vec!["a2", "a1"], "post-lift disallowed commit must be rejected");
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"]);

    rt.update(|s, _| s.block_group_b = false);
    step_frames(&mut rt, 1);
    rt.key(alt_key(Key::Down));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("a"), vec!["a2"]);
    assert_eq!(rt.state.ids("b"), vec!["a1", "b1", "b2"]);
}

#[test]
fn multi_select_confinement_excludes_locked_out_peer_groups() {
    // 1. cross_group(false): dragging a1 carries only [a1, a2], excluding selected b1.
    let mut app = two_group_app(false);
    app.use_multi = true;
    app.groups[0].items[0].selected = true;
    app.groups[0].items[1].selected = true;
    app.groups[1].items[0].selected = true;
    let mut rt = Runtime::new(app, confine_view, (260.0, 420.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    let ra1 = rect_of(&rt, &item_key("conf", "a1"));
    let rb2 = rect_of(&rt, &item_key("conf", "b2"));
    let cx = ra1[0] + 40.0;
    rt.pointer_move(cx, ra1[1] + 14.0);
    rt.pointer_down(cx, ra1[1] + 14.0);
    step_frames(&mut rt, 1);
    rt.pointer_move(cx, rb2[1] + 14.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.dragging_ids(), &["a1", "a2"]);
    rt.pointer_up(cx, rb2[1] + 14.0);
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.ids("b"), vec!["b1", "b2"], "b1 must stay untouched");

    // 2. Locked Group A + unlocked Groups B & C: dragging b1 carries [b1, c1], excluding locked a1.
    let mut locked_app = two_group_app(true);
    locked_app.use_multi = true;
    locked_app.groups[0].locked = true;
    locked_app.groups.push(CGroup {
        id: "c".into(),
        label: "Group C".into(),
        locked: false,
        items: vec![
            CItem { id: "c1".into(), label: "C1".into(), selected: true },
            CItem { id: "c2".into(), label: "C2".into(), selected: false },
        ],
    });
    locked_app.groups[0].items[0].selected = true; // a1 (locked!)
    locked_app.groups[1].items[0].selected = true; // b1 (unlocked)
    let mut lrt = Runtime::new(locked_app, confine_view, (260.0, 420.0), Env::new(true, 1.0));
    step_frames(&mut lrt, 2);

    let rb1 = rect_of(&lrt, &item_key("conf", "b1"));
    let rc2 = rect_of(&lrt, &item_key("conf", "c2"));
    let lcx = rb1[0] + 40.0;
    lrt.pointer_move(lcx, rb1[1] + 14.0);
    lrt.pointer_down(lcx, rb1[1] + 14.0);
    step_frames(&mut lrt, 1);
    lrt.pointer_move(lcx, rc2[1] + 24.0);
    step_frames(&mut lrt, 1);
    assert_eq!(lrt.state.sortable.dragging_ids(), &["b1", "c1"], "locked a1 must be excluded");
    lrt.pointer_up(lcx, rc2[1] + 24.0);
    step_frames(&mut lrt, 2);
    assert_eq!(lrt.state.ids("a"), vec!["a1", "a2"]);
    assert_eq!(lrt.state.ids("b"), vec!["b2"]);
    assert_eq!(lrt.state.ids("c"), vec!["c2", "b1", "c1"]);

    // Dragging a1 (only selected item in locked A) carries only [a1], excluding unlocked peers b1/c1.
    let ra1 = rect_of(&lrt, &item_key("conf", "a1"));
    let ra2 = rect_of(&lrt, &item_key("conf", "a2"));
    lrt.pointer_move(ra1[0] + 40.0, ra1[1] + 14.0);
    lrt.pointer_down(ra1[0] + 40.0, ra1[1] + 14.0);
    step_frames(&mut lrt, 1);
    lrt.pointer_move(ra1[0] + 40.0, ra2[1] + 24.0);
    step_frames(&mut lrt, 1);
    assert_eq!(lrt.state.sortable.dragging_ids(), &["a1"], "locked A must not carry peers from unlocked groups");
    lrt.pointer_up(ra1[0] + 40.0, ra2[1] + 24.0);
    step_frames(&mut lrt, 2);
    assert_eq!(lrt.state.ids("a"), vec!["a2", "a1"]);
}

#[test]
fn directional_keyboard_stepping_never_jumps_backward_when_current_group_disallowed() {
    use super::layout::step_keyboard_target_allowed;
    let mk_group = |id: &str, items: &[&str]| SortableGroupLayout {
        id: Some(id.into()),
        label: id.into(),
        header_rect: None,
        body_rect: None,
        collapsed: false,
        items: items.iter().map(|&s| SortableItemLayout { id: s.into(), label: s.into(), rect: [0.0; 4] }).collect(),
    };
    let layout = SortableLayout {
        groups: vec![mk_group("a", &["a1", "a2"]), mk_group("b", &["b1"]), mk_group("c", &["c1"])],
        ..SortableLayout::default()
    };
    let cur_b = SortableTarget { group: Some("b".into()), index: 0, gap: 0, on_header: false };
    // Only A allowed: Down from B must return None (never jump backward into A); Up steps to end of A.
    assert_eq!(step_keyboard_target_allowed(&layout, Some("b"), 0, &cur_b, KeyboardStep::Down, Some(&[true, false, false])), None);
    let up = step_keyboard_target_allowed(&layout, Some("b"), 0, &cur_b, KeyboardStep::Up, Some(&[true, false, false])).unwrap();
    assert_eq!((up.group.as_deref(), up.index), (Some("a"), 2));
    // A and C allowed (B disallowed): Down enters C[0], Up enters A[2], Start -> A[0], End -> C[1].
    let down = step_keyboard_target_allowed(&layout, Some("b"), 0, &cur_b, KeyboardStep::Down, Some(&[true, false, true])).unwrap();
    assert_eq!((down.group.as_deref(), down.index), (Some("c"), 0));
    let start = step_keyboard_target_allowed(&layout, Some("b"), 0, &cur_b, KeyboardStep::Start, Some(&[true, false, true])).unwrap();
    assert_eq!((start.group.as_deref(), start.index), (Some("a"), 0));
    let end = step_keyboard_target_allowed(&layout, Some("b"), 0, &cur_b, KeyboardStep::End, Some(&[true, false, true])).unwrap();
    assert_eq!((end.group.as_deref(), end.index), (Some("c"), 1));
    // Only C allowed from A[0]: Up returns None (never jumps forward into C); Down enters C[0].
    let cur_a = SortableTarget { group: Some("a".into()), index: 0, gap: 0, on_header: false };
    assert_eq!(step_keyboard_target_allowed(&layout, Some("a"), 0, &cur_a, KeyboardStep::Up, Some(&[false, false, true])), None);
    let down_a = step_keyboard_target_allowed(&layout, Some("a"), 0, &cur_a, KeyboardStep::Down, Some(&[false, false, true])).unwrap();
    assert_eq!((down_a.group.as_deref(), down_a.index), (Some("c"), 0));
}

#[test]
fn virtual_host_keyboard_lift_avoids_group_promotion_and_rechecks_can_move_on_commit() {
    let app = ListBoxHostApp {
        rows: vec![("c1".into(), "Name".into()), ("c2".into(), "Size".into()), ("c3".into(), "Date".into())],
        version: 0,
        use_virtual: true,
        use_handle: false,
        keyboard_mode: SortableKeyboardMode::Standard,
        block_move: true,
        use_can_move: true,
        sortable: SortableState::new(),
    };
    let mut rt = Runtime::new(app, listbox_host_view, (260.0, 200.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    // Virtual row builder evaluates live can_move: blocked rows advertise zero move actions.
    assert!(a11y_actions_by_label(&rt, "Name").is_empty());
    assert!(a11y_actions_by_label(&rt, "Size").is_empty());

    // Unblock, verify actions appear, focus opt-c1, and lift with Space.
    rt.update(|s, _| {
        s.block_move = false;
        s.version += 1;
    });
    step_frames(&mut rt, 2);
    assert_eq!(a11y_actions_by_label(&rt, "Name"), vec!["Move down"]);

    rt.key(KeyEvent::from(Key::Tab));
    step_frames(&mut rt, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-c1"));

    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("c1"));
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-c1"), "focus must stay on host option while lifted");

    // While lifted, transparent virtual list wrapper must NOT become focusable or promote to Role::Group!
    let list_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("lb-sort")).unwrap();
    assert_eq!(list_el.role, "none");
    assert!(!list_el.focusable, "transparent virtual list wrapper must not take focus while lifted");
    let nodes = a11y_map(&rt);
    assert!(!nodes.values().any(|n| matches!(n.role(), Role::Group | Role::List | Role::ListItem)));
    let (_, lb) = find_a11y(&nodes, Role::ListBox, "Columns");
    let (name_id, _) = find_a11y(&nodes, Role::ListBoxOption, "Name");
    assert!(lb.children().contains(&name_id), "ListBox must still directly own ListBoxOption while lifted");

    // Step down, then flip block_move=true BEFORE Enter: commit must be rejected cleanly.
    rt.key(KeyEvent::from(Key::Down));
    step_frames(&mut rt, 1);
    rt.update(|s, _| s.block_move = true);
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 2);
    assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
    assert_eq!(rt.state.rows.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["c1", "c2", "c3"]);

    // Unblock, lift, step down, and commit: reorders and retains focus on opt-c1.
    rt.update(|s, _| s.block_move = false);
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Down));
    step_frames(&mut rt, 1);
    rt.key(KeyEvent::from(Key::Enter));
    step_frames(&mut rt, 3);
    assert_eq!(rt.state.rows.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), vec!["c2", "c1", "c3"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("opt-c1"));
}
