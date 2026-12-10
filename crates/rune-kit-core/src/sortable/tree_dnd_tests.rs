//! Deterministic headless unit and accessibility tests for issue #4159:
//! - `SortableList::tree(bool)` switching container/item roles between `list`/`listitem` and
//!   `tree`/`treeitem` together across eager flat, eager grouped, and virtualized lists.
//! - `SortableItem::{level, expanded, position_in_set, selected}` (`focus_selected`) ARIA
//!   semantics on `treeitem` slots (and default flat `(index + 1, count)` fallback).
//! - `SortableItem::draggable(bool)` and `SortableList::virtual_draggable` disabling pointer drag,
//!   keyboard lift, `Alt+Arrow`, and `move-up`/`move-down` a11y actions while keeping
//!   `on_press`/`on_double_press`, neighboring reorder/drop-onto, and excluding locked rows from
//!   multi-drag `dragging_ids` (including offscreen virtual rows).
//! - `SortableList::can_drop_onto` live drop-onto evaluation on the first `Phase::Move` frame and
//!   on `Phase::Up` refresh, auto-enabling drop-onto while honoring `SortableItem::allow_drop_onto(false)`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use rune::accesskit::Role;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, el, text};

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
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn center_x(r: [f32; 4]) -> f32 {
    r[0] + r[2] * 0.5
}

fn a11y_actions_of<S: 'static>(rt: &Runtime<S>, label: &str) -> Vec<String> {
    let tree = rt.accessibility_tree();
    tree.nodes
        .iter()
        .find(|(_, n)| n.label() == Some(label))
        .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
        .unwrap_or_default()
}

#[derive(Clone, Debug)]
struct TreeNodeRow {
    id: String,
    label: String,
    parent: Option<String>,
    level: u32,
    expanded: Option<bool>,
    pos_in_set: Option<(usize, usize)>,
    selected: bool,
    item_draggable: bool,
    pred_draggable: bool,
    allow_drop_onto: Option<bool>,
}

impl TreeNodeRow {
    fn new(id: &str, label: &str, parent: Option<&str>, level: u32) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            parent: parent.map(str::to_owned),
            level,
            expanded: None,
            pos_in_set: None,
            selected: false,
            item_draggable: true,
            pred_draggable: true,
            allow_drop_onto: None,
        }
    }

    fn expanded(mut self, open: bool) -> Self {
        self.expanded = Some(open);
        self
    }

    fn pos(mut self, position: usize, size: usize) -> Self {
        self.pos_in_set = Some((position, size));
        self
    }

    fn selected(mut self, on: bool) -> Self {
        self.selected = on;
        self
    }

    fn item_draggable(mut self, on: bool) -> Self {
        self.item_draggable = on;
        self
    }

    fn pred_draggable(mut self, on: bool) -> Self {
        self.pred_draggable = on;
        self
    }

    fn drop_onto(mut self, allow: bool) -> Self {
        self.allow_drop_onto = Some(allow);
        self
    }
}

fn is_ancestor_of(rows: &[TreeNodeRow], ancestor_id: &str, candidate_id: &str) -> bool {
    let mut cur = rows.iter().find(|r| r.id == candidate_id).and_then(|r| r.parent.as_deref());
    let mut hops = 0;
    while let Some(pid) = cur {
        if pid == ancestor_id {
            return true;
        }
        hops += 1;
        if hops > rows.len() {
            break;
        }
        cur = rows.iter().find(|r| r.id == pid).and_then(|r| r.parent.as_deref());
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuildMode {
    EagerFlat,
    EagerGrouped,
    Virtual,
}

struct TreeApp {
    mode: BuildMode,
    tree_mode: bool,
    use_virtual_selected: bool,
    use_virtual_draggable: bool,
    use_can_drop_onto: bool,
    list_allow_drop_onto: bool,
    reject_target: Option<String>,
    version: u64,
    rows: Vec<TreeNodeRow>,
    sortable: SortableState,
    moves: Vec<SortableMove>,
    multi_moves: Vec<SortableMultiMove>,
    use_multi_handler: bool,
    drops_onto: Vec<SortableDropOnto>,
    presses: Vec<String>,
    double_presses: Vec<String>,
    drag_starts: usize,
    drop_onto_at_drag_start: Option<Option<String>>,
    pred_calls: Rc<RefCell<Vec<(Vec<String>, String)>>>,
    presentation: SortableDragPresentation,
}

impl TreeApp {
    fn new(mode: BuildMode, rows: Vec<TreeNodeRow>) -> Self {
        Self {
            mode,
            tree_mode: true,
            use_virtual_selected: false,
            use_virtual_draggable: false,
            use_can_drop_onto: false,
            list_allow_drop_onto: false,
            reject_target: None,
            version: 0,
            rows,
            sortable: SortableState::new(),
            moves: Vec::new(),
            multi_moves: Vec::new(),
            use_multi_handler: false,
            drops_onto: Vec::new(),
            presses: Vec::new(),
            double_presses: Vec::new(),
            drag_starts: 0,
            drop_onto_at_drag_start: None,
            pred_calls: Rc::new(RefCell::new(Vec::new())),
            presentation: SortableDragPresentation::Indicator,
        }
    }
}

fn build_row_item(row: &TreeNodeRow, set_selected_flag: bool) -> SortableItem {
    let pid = row.id.clone();
    let dpid = row.id.clone();
    let mut item = SortableItem::new(
        row.id.clone(),
        row.label.clone(),
        el().h(32.0).w_full().child(text(&row.label)),
    )
    .draggable(row.item_draggable)
    .on_press(move |s: &mut TreeApp| s.presses.push(pid.clone()))
    .on_double_press(move |s: &mut TreeApp| s.double_presses.push(dpid.clone()));
    if set_selected_flag {
        item = item.selected(row.selected);
    }
    if row.level > 0 {
        item = item.level(row.level);
    }
    if let Some(open) = row.expanded {
        item = item.expanded(open);
    }
    if let Some((pos, size)) = row.pos_in_set {
        item = item.position_in_set(pos, size);
    }
    if let Some(allow) = row.allow_drop_onto {
        item = item.allow_drop_onto(allow);
    }
    item
}

fn tree_view(s: &TreeApp, _: &mut Cx<TreeApp>) -> El {
    let k = Kit::neutral(true);
    let mut list = SortableList::new("layers")
        .label("Layers")
        .tree(s.tree_mode)
        .gap(0.0)
        .drag_presentation(s.presentation)
        .allow_drop_onto(s.list_allow_drop_onto)
        .state(&s.sortable, |s: &mut TreeApp| &mut s.sortable)
        .on_drag_start(|s: &mut TreeApp| {
            s.drag_starts += 1;
            s.drop_onto_at_drag_start = Some(s.sortable.drop_onto_target().map(str::to_owned));
        })
        .on_drop_onto(|s: &mut TreeApp, onto| s.drops_onto.push(onto));

    if s.use_multi_handler {
        list = list.on_move_multi(|s: &mut TreeApp, mv| s.multi_moves.push(mv));
    } else {
        list = list.on_move(|s: &mut TreeApp, mv| s.moves.push(mv));
    }

    if s.use_can_drop_onto {
        let log = s.pred_calls.clone();
        list = list.can_drop_onto(move |s: &TreeApp, dragged: &[String], target: &str| {
            log.borrow_mut().push((dragged.to_vec(), target.to_owned()));
            if s.reject_target.as_deref() == Some(target) {
                return false;
            }
            !dragged.iter().any(|d| is_ancestor_of(&s.rows, d, target))
        });
    }

    let set_flag = !(s.mode == BuildMode::Virtual && s.use_virtual_selected);
    list = match s.mode {
        BuildMode::EagerFlat => {
            list.items(s.rows.iter().map(|r| build_row_item(r, true)))
        }
        BuildMode::EagerGrouped => list.groups([SortableGroup::new("g1", "Scene")
            .items(s.rows.iter().map(|r| build_row_item(r, true)))]),
        BuildMode::Virtual => {
            let mut v = list
                .virtual_rows(
                    s.rows.len(),
                    32.0,
                    |s: &TreeApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
                    move |s: &TreeApp, i| build_row_item(&s.rows[i], set_flag),
                )
                .virtual_rows_version(s.version);
            if s.use_virtual_selected {
                v = v.virtual_selected(|s: &TreeApp, i| s.rows[i].selected);
            }
            if s.use_virtual_draggable {
                v = v.virtual_draggable(|s: &TreeApp, i| s.rows[i].pred_draggable);
            }
            v
        }
    };

    list.build(&k)
}

#[test]
fn tree_mode_a11y_roles_and_metadata_eager_and_virtual() {
    let make_rows = || {
        vec![
            TreeNodeRow::new("root-a", "Group A", None, 1)
                .expanded(true)
                .pos(1, 2)
                .selected(true),
            TreeNodeRow::new("child-a1", "Child A1", Some("root-a"), 2)
                .expanded(false)
                .pos(1, 2),
            TreeNodeRow::new("child-a2", "Child A2", Some("root-a"), 2)
                .pos(2, 2)
                .selected(true),
            // Omits explicit position_in_set to verify flat (index + 1, count) fallback.
            TreeNodeRow::new("root-b", "Group B", None, 1),
        ]
    };

    // Default (tree = false) keeps list/listitem roles with flat (index + 1, count).
    let mut flat_app = TreeApp::new(
        BuildMode::EagerFlat,
        vec![
            TreeNodeRow::new("a", "Alpha", None, 0),
            TreeNodeRow::new("b", "Beta", None, 0),
        ],
    );
    flat_app.tree_mode = false;
    let mut flat_rt = Runtime::new(flat_app, tree_view, (260.0, 220.0), Env::new(true, 1.0));
    step_frames(&mut flat_rt, 2);
    let flat_tree = flat_rt.accessibility_tree();
    assert!(flat_tree.nodes.iter().any(|(_, n)| n.role() == Role::List && n.label() == Some("Layers")));
    let alpha = flat_tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::ListItem && n.label() == Some("Alpha"))
        .map(|(_, n)| n)
        .expect("Alpha should have ListItem role");
    assert_eq!(alpha.level(), None);
    assert_eq!(alpha.is_expanded(), None);
    assert_eq!(alpha.position_in_set(), Some(0));

    // tree(true) switches container -> Role::Tree and slots -> Role::TreeItem together,
    // preserving level, expanded, sibling position_in_set/size_of_set, and focus_selected.
    for (mode, use_virt_sel, tag) in [
        (BuildMode::EagerFlat, false, "eager-flat"),
        (BuildMode::EagerGrouped, false, "eager-grouped"),
        (BuildMode::Virtual, false, "virtual-flag"),
        (BuildMode::Virtual, true, "virtual-predicate"),
    ] {
        let mut app = TreeApp::new(mode, make_rows());
        app.use_virtual_selected = use_virt_sel;
        let mut rt = Runtime::new(app, tree_view, (260.0, 260.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let a11y = rt.accessibility_tree();
        assert!(
            a11y.nodes.iter().any(|(_, n)| n.role() == Role::Tree && n.label() == Some("Layers")),
            "container should have Role::Tree ({tag})"
        );
        assert!(
            !a11y.nodes.iter().any(|(_, n)| n.role() == Role::ListItem),
            "no ListItem nodes expected in tree mode ({tag})"
        );

        let find_item = |label: &str| {
            a11y.nodes
                .iter()
                .find(|(_, n)| n.role() == Role::TreeItem && n.label() == Some(label))
                .map(|(_, n)| n)
                .unwrap_or_else(|| panic!("missing TreeItem {label:?} ({tag})"))
        };

        let root_a = find_item("Group A");
        assert_eq!(root_a.level(), Some(0), "level 1 maps to 0-based 0 ({tag})");
        assert_eq!(root_a.is_expanded(), Some(true), "expanded=true ({tag})");
        assert_eq!(root_a.position_in_set(), Some(0), "pos 1 -> 0 ({tag})");
        assert_eq!(root_a.size_of_set(), Some(2), "sibling setsize 2 ({tag})");
        assert_eq!(root_a.is_selected(), Some(true), "selected=true ({tag})");

        let child_a1 = find_item("Child A1");
        assert_eq!(child_a1.level(), Some(1), "level 2 -> 1 ({tag})");
        assert_eq!(child_a1.is_expanded(), Some(false), "expanded=false ({tag})");
        assert_eq!(child_a1.position_in_set(), Some(0), "pos 1 -> 0 ({tag})");
        assert_eq!(child_a1.size_of_set(), Some(2), "sibling setsize 2 ({tag})");
        assert_eq!(child_a1.is_selected(), None, "selected=false omits is_selected ({tag})");

        let child_a2 = find_item("Child A2");
        assert_eq!(child_a2.level(), Some(1), "level 2 -> 1 ({tag})");
        assert_eq!(child_a2.is_expanded(), None, "leaf omits expanded ({tag})");
        assert_eq!(child_a2.position_in_set(), Some(1), "pos 2 -> 1 ({tag})");
        assert_eq!(child_a2.size_of_set(), Some(2), "sibling setsize 2 ({tag})");
        assert_eq!(child_a2.is_selected(), Some(true), "selected=true ({tag})");

        let root_b = find_item("Group B");
        assert_eq!(root_b.level(), Some(0), "level 1 -> 0 ({tag})");
        assert_eq!(root_b.is_expanded(), None, "leaf omits expanded ({tag})");
        assert_eq!(root_b.position_in_set(), Some(3), "fallback flat index 4 -> 3 ({tag})");
        assert_eq!(root_b.size_of_set(), Some(4), "fallback flat count 4 ({tag})");

        // Live selection toggle updates ElementInfo::item_selected and AccessKit is_selected.
        rt.update(|s, _| {
            s.rows[0].selected = false;
            s.rows[1].selected = true;
            s.version += 1;
        });
        step_frames(&mut rt, 2);
        let elems = rt.elements();
        let info_a = elems.iter().find(|e| e.key.as_deref() == Some("layers-item-root-a")).unwrap();
        let info_a1 =
            elems.iter().find(|e| e.key.as_deref() == Some("layers-item-child-a1")).unwrap();
        assert!(!info_a.item_selected, "toggled off ({tag})");
        assert!(info_a1.item_selected, "toggled on ({tag})");
        let a11y2 = rt.accessibility_tree();
        let (_, node_a1) = a11y2
            .nodes
            .iter()
            .find(|(_, n)| n.role() == Role::TreeItem && n.label() == Some("Child A1"))
            .unwrap();
        assert_eq!(node_a1.is_selected(), Some(true), "a11y selected updated ({tag})");
    }
}

#[test]
fn before_into_after_drop_intents_and_opt_out_eager_and_virtual() {
    for (mode, tag) in [(BuildMode::EagerFlat, "eager"), (BuildMode::Virtual, "virtual")] {
        let rows = vec![
            TreeNodeRow::new("src", "Source", None, 1),
            TreeNodeRow::new("folder", "Folder", None, 1).expanded(true),
            TreeNodeRow::new("leaf", "Leaf Opt-Out", None, 1).drop_onto(false),
            TreeNodeRow::new("tail", "Tail", None, 1),
        ];
        // Note: list_allow_drop_onto stays `false`; can_drop_onto enables drop-onto on its own!
        let mut app = TreeApp::new(mode, rows);
        app.use_can_drop_onto = true;
        let mut rt = Runtime::new(app, tree_view, (260.0, 260.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let r_src = rect_of(&rt, &item_key("layers", "src"));
        let r_folder = rect_of(&rt, &item_key("layers", "folder"));
        let r_leaf = rect_of(&rt, &item_key("layers", "leaf"));
        let x = center_x(r_src);
        let y_src = r_src[1] + r_src[3] * 0.5;

        // 1. Before (top 25% of `folder`: 0.1 * h) -> gap 1 (no-op for index 0 -> index 0), not Onto.
        rt.pointer_move(x, y_src);
        rt.pointer_down(x, y_src);
        rt.pointer_move(x, r_folder[1] + r_folder[3] * 0.1);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.drop_onto_target(), None, "Before band not drop-onto ({tag})");
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(1), "Before gap ({tag})");

        // 2. Into (middle 50% of `folder`: 0.5 * h) -> drop_onto_target = Some("folder").
        rt.pointer_move(x, r_folder[1] + r_folder[3] * 0.5);
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.sortable.drop_onto_target(),
            Some("folder"),
            "Into band targets folder ({tag})"
        );
        assert_eq!(rt.state.sortable.target(), None, "Into clears gap target ({tag})");

        // 3. After (bottom 25% of `folder`: 0.9 * h) -> gap 2, commits reorder after folder.
        rt.pointer_move(x, r_folder[1] + r_folder[3] * 0.9);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.drop_onto_target(), None, "After band not drop-onto ({tag})");
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(2), "After gap ({tag})");
        rt.pointer_up(x, r_folder[1] + r_folder[3] * 0.9);
        step_frames(&mut rt, 1);
        assert!(rt.state.drops_onto.is_empty(), "After did not fire on_drop_onto ({tag})");
        assert_eq!(rt.state.moves.len(), 1, "After fired on_move ({tag})");
        assert_eq!(rt.state.moves[0].to_index, 1, "After destination index ({tag})");

        // 4. Commit Into on `folder`.
        rt.state.moves.clear();
        rt.pointer_move(x, y_src);
        rt.pointer_down(x, y_src);
        rt.pointer_move(x, r_folder[1] + r_folder[3] * 0.5);
        rt.pointer_up(x, r_folder[1] + r_folder[3] * 0.5);
        step_frames(&mut rt, 1);
        assert!(rt.state.moves.is_empty(), "Into did not fire on_move ({tag})");
        assert_eq!(rt.state.drops_onto.len(), 1, "Into fired on_drop_onto ({tag})");
        assert_eq!(rt.state.drops_onto[0].item_ids, vec!["src"]);
        assert_eq!(rt.state.drops_onto[0].target_id, "folder");

        // 5. Per-item `allow_drop_onto(false)` opts `leaf` out without invoking `can_drop_onto`.
        rt.state.drops_onto.clear();
        rt.state.pred_calls.borrow_mut().clear();
        rt.pointer_move(x, y_src);
        rt.pointer_down(x, y_src);
        rt.pointer_move(x, r_leaf[1] + r_leaf[3] * 0.4);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.drop_onto_target(), None, "opt-out blocks drop-onto ({tag})");
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(2), "falls back to Before ({tag})");
        assert!(
            rt.state.pred_calls.borrow().iter().all(|(_, t)| t != "leaf"),
            "predicate must not accept or run on opted-out leaf ({tag})"
        );
        rt.pointer_move(x, r_leaf[1] + r_leaf[3] * 0.6);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(3), "falls back to After ({tag})");
        rt.pointer_up(x, r_leaf[1] + r_leaf[3] * 0.6);
        step_frames(&mut rt, 1);
        assert!(rt.state.drops_onto.is_empty(), "opt-out release never drops onto ({tag})");
        assert_eq!(rt.state.moves.len(), 1, "opt-out falls back to gap move ({tag})");
        assert_eq!(rt.state.moves[0].to_index, 2, "opt-out After index ({tag})");
    }
}

#[test]
fn can_drop_onto_rejects_ancestor_into_descendant_on_first_frame_and_phase_up() {
    for (mode, tag) in [(BuildMode::EagerFlat, "eager"), (BuildMode::Virtual, "virtual")] {
        let rows = vec![
            TreeNodeRow::new("root_a", "Root A", None, 1).expanded(true),
            TreeNodeRow::new("child_a1", "Child A1", Some("root_a"), 2).expanded(true),
            TreeNodeRow::new("grand_a1", "Grand A1", Some("child_a1"), 3),
            TreeNodeRow::new("root_b", "Root B", None, 1).expanded(true),
        ];
        let mut app = TreeApp::new(mode, rows);
        app.use_can_drop_onto = true;
        let mut rt = Runtime::new(app, tree_view, (260.0, 260.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let r_root_a = rect_of(&rt, &item_key("layers", "root_a"));
        let r_child = rect_of(&rt, &item_key("layers", "child_a1"));
        let r_grand = rect_of(&rt, &item_key("layers", "grand_a1"));
        let r_root_b = rect_of(&rt, &item_key("layers", "root_b"));
        let x = center_x(r_root_a);
        let y_a = r_root_a[1] + r_root_a[3] * 0.5;

        // First Phase::Move crossing SLOP lands directly in middle of descendant `child_a1`
        // BEFORE any view rebuild runs. Must NOT flash drop_onto_target == Some("child_a1").
        rt.pointer_move(x, y_a);
        rt.pointer_down(x, y_a);
        rt.pointer_move(x, r_child[1] + r_child[3] * 0.5);
        step_frames(&mut rt, 1);

        assert_eq!(rt.state.drag_starts, 1, "drag started ({tag})");
        assert_eq!(
            rt.state.drop_onto_at_drag_start,
            Some(None),
            "on_drag_start must see rejected drop_onto on first move frame ({tag})"
        );
        assert_eq!(
            rt.state.sortable.drop_onto_target(),
            None,
            "first frame must not highlight child descendant ({tag})"
        );
        assert_eq!(
            rt.state.sortable.target().map(|t| t.gap),
            Some(2),
            "rejected mid-band falls back to midpoint gap ({tag})"
        );
        assert_eq!(
            rt.state.pred_calls.borrow().last().cloned(),
            Some((vec!["root_a".into()], "child_a1".into())),
            "predicate got live dragged_ids and target_id ({tag})"
        );

        // Deep descendant `grand_a1` is also rejected.
        rt.pointer_move(x, r_grand[1] + r_grand[3] * 0.4);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.drop_onto_target(), None, "grandchild rejected ({tag})");
        assert_eq!(rt.state.sortable.target().map(|t| t.gap), Some(2), "grandchild Before ({tag})");

        // Unrelated branch `root_b` is approved.
        rt.pointer_move(x, r_root_b[1] + r_root_b[3] * 0.6);
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.sortable.drop_onto_target(),
            Some("root_b"),
            "valid branch approved ({tag})"
        );

        // Mutate state so `root_b` becomes rejected right before Phase::Up (no Move/frame between).
        rt.state.reject_target = Some("root_b".into());
        rt.pointer_up(x, r_root_b[1] + r_root_b[3] * 0.6);
        step_frames(&mut rt, 1);
        assert!(
            rt.state.drops_onto.is_empty(),
            "Phase::Up refresh must reject newly invalid drop target ({tag})"
        );
        assert_eq!(rt.state.moves.len(), 1, "Phase::Up rejection falls back to gap move ({tag})");
        assert_eq!(rt.state.moves[0].to_index, 3, "fallback after root_b ({tag})");
    }
}

#[test]
fn can_drop_onto_preserves_target_group_in_grouped_eager_list() {
    struct GroupedDropApp {
        sortable: SortableState,
        allow_g2_b: bool,
        drops: Vec<SortableDropOnto>,
        moves: Vec<SortableMove>,
    }

    fn view(s: &GroupedDropApp, _: &mut Cx<GroupedDropApp>) -> El {
        let k = Kit::neutral(true);
        SortableList::new("grptree")
            .tree(true)
            .gap(0.0)
            .group_gap(4.0)
            .drag_presentation(SortableDragPresentation::Indicator)
            .state(&s.sortable, |s: &mut GroupedDropApp| &mut s.sortable)
            .can_drop_onto(|s: &GroupedDropApp, dragged, target| {
                dragged == ["a"] && (target != "b" || s.allow_g2_b)
            })
            .on_drop_onto(|s: &mut GroupedDropApp, onto| s.drops.push(onto))
            .on_move(|s: &mut GroupedDropApp, mv| s.moves.push(mv))
            .groups([
                SortableGroup::new("g1", "One")
                    .item(SortableItem::new("a", "A", el().h(32.0).w_full().child(text("A")))),
                SortableGroup::new("g2", "Two")
                    .item(SortableItem::new("b", "B", el().h(32.0).w_full().child(text("B")))),
            ])
            .build(&k)
    }

    let app = GroupedDropApp {
        sortable: SortableState::new(),
        allow_g2_b: true,
        drops: Vec::new(),
        moves: Vec::new(),
    };
    let mut rt = Runtime::new(app, view, (240.0, 220.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    let ra = rect_of(&rt, &item_key("grptree", "a"));
    let rb = rect_of(&rt, &item_key("grptree", "b"));
    let x = center_x(ra);

    // Allowed drop preserves target_group = Some("g2").
    rt.pointer_move(x, ra[1] + 16.0);
    rt.pointer_down(x, ra[1] + 16.0);
    rt.pointer_move(x, rb[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.drop_onto_target(), Some("b"));
    rt.pointer_up(x, rb[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.drops.len(), 1);
    assert_eq!(rt.state.drops[0].target_id, "b");
    assert_eq!(rt.state.drops[0].target_group.as_deref(), Some("g2"));

    // Rejected drop falls back to grouped gap move into g2.
    rt.state.drops.clear();
    rt.state.allow_g2_b = false;
    rt.pointer_move(x, ra[1] + 16.0);
    rt.pointer_down(x, ra[1] + 16.0);
    rt.pointer_move(x, rb[1] + 12.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.drop_onto_target(), None);
    rt.pointer_up(x, rb[1] + 12.0);
    step_frames(&mut rt, 1);
    assert!(rt.state.drops.is_empty());
    assert_eq!(rt.state.moves.len(), 1);
    assert_eq!(rt.state.moves[0].to_group.as_deref(), Some("g2"));
    assert_eq!(rt.state.moves[0].to_index, 0);
}

#[test]
fn draggable_false_blocks_drag_keyboard_and_a11y_keeps_press_and_neighbors() {
    for (mode, tag) in [(BuildMode::EagerFlat, "eager"), (BuildMode::Virtual, "virtual")] {
        let rows = vec![
            TreeNodeRow::new("top", "Top", None, 1),
            TreeNodeRow::new("locked", "Locked", None, 1).item_draggable(false),
            TreeNodeRow::new("bot", "Bottom", None, 1),
        ];
        let mut app = TreeApp::new(mode, rows);
        app.use_can_drop_onto = true;
        let mut rt = Runtime::new(app, tree_view, (260.0, 220.0), Env::new(true, 1.0));
        step_frames(&mut rt, 2);

        let r_top = rect_of(&rt, &item_key("layers", "top"));
        let r_locked = rect_of(&rt, &item_key("layers", "locked"));
        let x = center_x(r_locked);
        let y_locked = r_locked[1] + r_locked[3] * 0.5;

        // 1. AccessKit custom actions omit Move up / Move down on locked, keep on siblings.
        assert!(a11y_actions_of(&rt, "Locked").is_empty(), "locked has no move actions ({tag})");
        assert_eq!(a11y_actions_of(&rt, "Top"), vec!["Move down"], "Top keeps Move down ({tag})");
        assert_eq!(a11y_actions_of(&rt, "Bottom"), vec!["Move up"], "Bottom keeps Move up ({tag})");

        // 2. Pointer drag attempt on locked row does nothing.
        rt.pointer_move(x, y_locked);
        rt.pointer_down(x, y_locked);
        rt.pointer_move(x, y_locked + 40.0);
        step_frames(&mut rt, 1);
        assert!(!rt.state.sortable.is_active(), "locked cannot start drag ({tag})");
        rt.pointer_up(x, y_locked + 40.0);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.drag_starts, 0, "on_drag_start not called ({tag})");
        assert!(rt.state.moves.is_empty(), "no move emitted ({tag})");

        // 3. Single and double click on locked row still invoke on_press / on_double_press.
        rt.state.presses.clear();
        rt.state.double_presses.clear();
        rt.pointer_move(x, y_locked);
        rt.pointer_down(x, y_locked);
        rt.pointer_up(x, y_locked);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["locked"], "on_press fires on locked ({tag})");
        rt.pointer_down(x, y_locked);
        rt.pointer_up(x, y_locked);
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.double_presses,
            vec!["locked"],
            "on_double_press fires on locked ({tag})"
        );

        // 4. Keyboard lift (Space/Enter) and Alt+Arrow do NOT lift or move locked row.
        let locked_key = item_key("layers", "locked");
        rt.update(|_, tx| tx.focus(locked_key.clone(), true));
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).as_deref(),
            Some(locked_key.as_str()),
            "focus should be on locked row ({tag})"
        );
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        rt.key(KeyEvent::from(Key::Enter));
        rt.key(KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } });
        rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), None, "locked never lifted ({tag})");
        assert!(rt.state.moves.is_empty(), "Alt+Arrow blocked on locked ({tag})");

        // 5. Draggable row can reorder AFTER locked row.
        let y_top = r_top[1] + r_top[3] * 0.5;
        rt.pointer_down(x, y_top);
        rt.pointer_move(x, r_locked[1] + r_locked[3] * 0.9);
        rt.pointer_up(x, r_locked[1] + r_locked[3] * 0.9);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.moves.len(), 1, "sibling reordered past locked ({tag})");
        assert_eq!(rt.state.moves[0].to_index, 1, "landed after locked ({tag})");

        // 6. Draggable row can drop ONTO locked row.
        rt.state.moves.clear();
        rt.pointer_move(x, y_top);
        rt.pointer_down(x, y_top);
        rt.pointer_move(x, y_locked);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.drop_onto_target(), Some("locked"), "drop onto locked ({tag})");
        rt.pointer_up(x, y_locked);
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.drops_onto.len(), 1, "committed drop onto locked ({tag})");
        assert_eq!(rt.state.drops_onto[0].target_id, "locked");
    }
}

#[test]
fn multi_drag_excludes_non_draggable_eager_and_virtual_offscreen_tree() {
    // 1. Eager flat: mixed selection [locked_a, b, c] carries only ["b", "c"].
    let eager_rows = vec![
        TreeNodeRow::new("locked_a", "Locked A", None, 1).selected(true).item_draggable(false),
        TreeNodeRow::new("b", "Item B", None, 1).selected(true),
        TreeNodeRow::new("c", "Item C", None, 1).selected(true),
        TreeNodeRow::new("target", "Target Folder", None, 1).expanded(true),
    ];
    let mut eager_app = TreeApp::new(BuildMode::EagerFlat, eager_rows);
    eager_app.use_multi_handler = true;
    eager_app.use_can_drop_onto = true;
    let mut rt = Runtime::new(eager_app, tree_view, (260.0, 240.0), Env::new(true, 1.0));
    step_frames(&mut rt, 2);

    let rb = rect_of(&rt, &item_key("layers", "b"));
    let rtgt = rect_of(&rt, &item_key("layers", "target"));
    let x = center_x(rb);
    rt.pointer_move(x, rb[1] + 16.0);
    rt.pointer_down(x, rb[1] + 16.0);
    rt.pointer_move(x, rtgt[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.dragging_ids(), &["b", "c"]);
    rt.pointer_up(x, rtgt[1] + 16.0);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.drops_onto.len(), 1);
    assert_eq!(rt.state.drops_onto[0].item_ids, vec!["b", "c"]);
    assert_eq!(rt.state.drops_onto[0].target_id, "target");

    // 2. Eager flat: when only 1 selected item is draggable, dragging_ids has len 1.
    rt.update(|s, _| s.rows[2].selected = false);
    step_frames(&mut rt, 2);
    rt.pointer_move(x, rb[1] + 16.0);
    rt.pointer_down(x, rb[1] + 16.0);
    rt.pointer_move(x, rtgt[1] + rtgt[3] * 0.9);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.sortable.dragging_ids(), &["b"]);
    rt.pointer_up(x, rtgt[1] + rtgt[3] * 0.9);
    step_frames(&mut rt, 1);
    assert_eq!(rt.state.multi_moves.last().unwrap().item_ids, vec!["b"]);

    // 3. Virtualized flattened tree (60 rows, 180px viewport -> rows 40+ are offscreen):
    //    excludes mounted item draggable(false), mounted virtual_draggable=false, AND offscreen
    //    virtual_draggable=false while carrying offscreen draggable selection!
    let mut vrows = Vec::with_capacity(60);
    for i in 0..60 {
        let id = format!("r{i}");
        let label = format!("Row {i}");
        let r = match i {
            0 => TreeNodeRow::new("r0", "Folder 0", None, 1).expanded(true).selected(true),
            1 => TreeNodeRow::new("r1", "Child of 0", Some("r0"), 2),
            2 => TreeNodeRow::new("r2", "Mounted Item Locked", None, 1)
                .selected(true)
                .item_draggable(false),
            3 => TreeNodeRow::new("r3", "Mounted Pred Locked", None, 1)
                .selected(true)
                .pred_draggable(false),
            4 => TreeNodeRow::new("r4", "Valid Folder", None, 1).expanded(true),
            40 => TreeNodeRow::new("r40", "Offscreen Locked", None, 1)
                .selected(true)
                .pred_draggable(false),
            45 => TreeNodeRow::new("r45", "Offscreen Draggable", None, 1).selected(true),
            _ => TreeNodeRow::new(&id, &label, None, 1),
        };
        vrows.push(r);
    }
    let mut vapp = TreeApp::new(BuildMode::Virtual, vrows);
    vapp.use_virtual_selected = true;
    vapp.use_virtual_draggable = true;
    vapp.use_multi_handler = true;
    vapp.use_can_drop_onto = true;
    let mut vrt = Runtime::new(vapp, tree_view, (260.0, 180.0), Env::new(true, 1.0));
    step_frames(&mut vrt, 3);

    // Confirm row 45 is genuinely offscreen (unmounted).
    assert!(
        !vrt.elements().iter().any(|e| e.key.as_deref() == Some("layers-item-r45")),
        "r45 should be unmounted outside viewport"
    );

    let r0 = rect_of(&vrt, &item_key("layers", "r0"));
    let r1 = rect_of(&vrt, &item_key("layers", "r1"));
    let r4 = rect_of(&vrt, &item_key("layers", "r4"));
    let vx = center_x(r0);

    // First Phase::Move directly onto descendant `r1` rejects cycle and carries ["r0", "r45"].
    vrt.pointer_move(vx, r0[1] + 16.0);
    vrt.pointer_down(vx, r0[1] + 16.0);
    vrt.pointer_move(vx, r1[1] + 16.0);
    step_frames(&mut vrt, 1);
    assert_eq!(vrt.state.sortable.dragging_ids(), &["r0", "r45"]);
    assert_eq!(vrt.state.sortable.drop_onto_target(), None, "descendant r1 rejected on first move");

    // Move onto valid folder `r4` -> drop_onto commits ["r0", "r45"] onto "r4".
    vrt.pointer_move(vx, r4[1] + 16.0);
    step_frames(&mut vrt, 1);
    assert_eq!(vrt.state.sortable.drop_onto_target(), Some("r4"));
    vrt.pointer_up(vx, r4[1] + 16.0);
    step_frames(&mut vrt, 1);
    assert_eq!(vrt.state.drops_onto.len(), 1);
    assert_eq!(vrt.state.drops_onto[0].item_ids, vec!["r0", "r45"]);
    assert_eq!(vrt.state.drops_onto[0].target_id, "r4");

    // Gap reorder after `r4` commits exact post-removal index (r0 removed before gap 5 -> index 4).
    vrt.pointer_move(vx, r0[1] + 16.0);
    vrt.pointer_down(vx, r0[1] + 16.0);
    vrt.pointer_move(vx, r4[1] + r4[3] * 0.9);
    vrt.pointer_up(vx, r4[1] + r4[3] * 0.9);
    step_frames(&mut vrt, 1);
    assert_eq!(vrt.state.multi_moves.len(), 1);
    assert_eq!(vrt.state.multi_moves[0].item_ids, vec!["r0", "r45"]);
    assert_eq!(vrt.state.multi_moves[0].to_index, 4);

    // Flipping virtual_draggable live (without rebuilding rows) immediately blocks dragging r0.
    vrt.state.rows[0].pred_draggable = false;
    let starts_before = vrt.state.drag_starts;
    vrt.pointer_move(vx, r0[1] + 16.0);
    vrt.pointer_down(vx, r0[1] + 16.0);
    vrt.pointer_move(vx, r4[1] + 16.0);
    step_frames(&mut vrt, 1);
    assert!(!vrt.state.sortable.is_active(), "live virtual_draggable=false blocks drag");
    vrt.pointer_up(vx, r4[1] + 16.0);
    step_frames(&mut vrt, 1);
    assert_eq!(vrt.state.drag_starts, starts_before);
}
