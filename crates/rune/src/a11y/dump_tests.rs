//! Completeness checks for the accessibility JSON dump's action table.

use std::collections::HashSet;

use rune_a11y::{
    Action, CustomAction, Node, NodeId, Rect, Role, TextPosition, TextSelection, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
};
use rune_json::Value;

use super::dump::{self, ACTIONS};
use crate::runtime::{HashMap as FxMap, HashSet as FxSet};
use crate::{Cx, El, Env, Link, Runtime, TextEdit, col, el, rich, row, text, text_input};

/// Every variant of `rune_a11y::Action`, kept exhaustive by the match below so an
/// upgrade that adds a new action variant cannot silently escape the check.
const ALL_A11Y_ACTIONS: [Action; 18] = [
    Action::Click,
    Action::Focus,
    Action::Collapse,
    Action::Expand,
    Action::CustomAction,
    Action::Decrement,
    Action::Increment,
    Action::ReplaceSelectedText,
    Action::ScrollDown,
    Action::ScrollLeft,
    Action::ScrollRight,
    Action::ScrollUp,
    Action::ScrollIntoView,
    Action::ScrollToPoint,
    Action::SetScrollOffset,
    Action::SetTextSelection,
    Action::SetValue,
    Action::ShowContextMenu,
];

const _: () = {
    let mut i = 0;
    while i < ALL_A11Y_ACTIONS.len() {
        match ALL_A11Y_ACTIONS[i] {
            Action::Click
            | Action::Focus
            | Action::Collapse
            | Action::Expand
            | Action::CustomAction
            | Action::Decrement
            | Action::Increment
            | Action::ReplaceSelectedText
            | Action::ScrollDown
            | Action::ScrollLeft
            | Action::ScrollRight
            | Action::ScrollUp
            | Action::ScrollIntoView
            | Action::ScrollToPoint
            | Action::SetScrollOffset
            | Action::SetTextSelection
            | Action::SetValue
            | Action::ShowContextMenu => (),
        };
        i += 1;
    }
};

#[derive(Default)]
struct AllActions {
    field: TextEdit,
}

fn scene(s: &AllActions, _: &mut Cx<AllActions>) -> El {
    col().w_full().gap(4.0)
        .child(
            row().key("btn").role("button").focusable(true)
                .on_press(|_: &mut AllActions| {})
                .on_secondary_press(|_: &mut AllActions, _, _| {})
                .a11y_action("pin", "Pin", |_: &mut AllActions, _| {})
                .child(text("Action")),
        )
        .child(
            row().key("closed").role("button").expanded(false)
                .on_press(|_: &mut AllActions| {})
                .child(text("Closed")),
        )
        .child(
            row().key("open").role("button").expanded(true)
                .on_press(|_: &mut AllActions| {})
                .child(text("Open")),
        )
        .child(
            el().key("slider").role("slider").label("Volume")
                .range_value(5.0, 0.0, 10.0).range_step(1.0)
                .size(100.0, 12.0)
                .on_step(|_: &mut AllActions, _, _| {}),
        )
        .child(
            text_input(&s.field, crate::tok::type_::BODY).key("field").label("Name")
                .single_line().w(160.0)
                .on_edit(|s: &mut AllActions| &mut s.field),
        )
        .child(
            rich("Read the spec now.", vec![]).key("para").w(240.0).focusable(true)
                .link(Link::new(9..13, "https://example.com/spec"))
                .on_link(|_: &mut AllActions, _, _| {})
                .on_link_secondary(|_: &mut AllActions, _, _, _| {}),
        )
        .child(
            col().key("scroller").size(120.0, 80.0).scroll_xy()
                .child(
                    col().size(400.0, 300.0)
                        .child(text("Inside scroll").key("inside")),
                ),
        )
}

fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key { return Some(v); }
    v["children"].as_array()?.iter().find_map(|c| find(c, key))
}

fn collect_json_actions<'a>(v: &'a Value, out: &mut HashSet<&'a str>) {
    if let Some(arr) = v["actions"].as_array() {
        for s in arr.iter().filter_map(Value::as_str) {
            out.insert(s);
        }
    }
    if let Some(children) = v["children"].as_array() {
        for c in children {
            collect_json_actions(c, out);
        }
    }
}

#[test]
fn dump_actions_cover_every_emitted_action_including_scroll_right() {
    let mut rt = Runtime::new(AllActions::default(), scene, (400.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let table: Vec<Action> = ACTIONS.iter().map(|(a, _)| *a).collect();
    let mut seen_table_actions = HashSet::new();
    let mut seen_table_names = HashSet::new();
    for &(action, name) in &ACTIONS {
        assert!(seen_table_actions.insert(action as u8), "duplicate action in dump::ACTIONS: {action:?}");
        assert!(seen_table_names.insert(name), "duplicate name in dump::ACTIONS: {name:?}");
    }

    let tree = rt.accessibility_tree();
    let mut emitted = HashSet::new();
    for (_, node) in &tree.nodes {
        for action in ALL_A11Y_ACTIONS {
            if node.supports_action(action) {
                assert!(
                    table.contains(&action),
                    "node {:?} (key={:?}) supports {action:?}, which is missing from a11y::dump::ACTIONS",
                    node.role(),
                    node.author_id(),
                );
                emitted.insert(action as u8);
            }
        }
    }

    for &(action, name) in &ACTIONS {
        assert!(
            emitted.contains(&(action as u8)),
            "a11y::dump::ACTIONS entry ({action:?}, {name:?}) was not emitted by any node in the test scene",
        );
    }

    let json = rt.accessibility_json();
    let scroller = find(&json, "scroller").expect("two-way scroll view in accessibility JSON");
    let scroller_actions: Vec<&str> = scroller["actions"]
        .as_array()
        .expect("scroller actions array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for expected in ["scroll-up", "scroll-down", "scroll-left", "scroll-right", "set-scroll-offset"] {
        assert!(
            scroller_actions.contains(&expected),
            "scroller actions {scroller_actions:?} missing {expected:?}",
        );
    }

    let mut json_actions = HashSet::new();
    collect_json_actions(&json, &mut json_actions);
    for &(_, name) in &ACTIONS {
        assert!(json_actions.contains(name), "dumped JSON missing action {name:?}");
    }
}

#[test]
fn non_finite_range_value_omits_numeric_value_while_keeping_bounds_step_and_text() {
    fn range_scene(val: &f64, _: &mut Cx<f64>) -> El {
        let mut slider = el()
            .key("opacity")
            .role("slider")
            .label("Opacity")
            .range_value(*val, 0.0, 100.0)
            .range_step(5.0)
            .focusable(true)
            .size(160.0, 24.0)
            .on_step(|_: &mut f64, _, _| {})
            .on_set_value(|s: &mut f64, v, _| *s = v);
        slider = if val.is_finite() {
            slider.a11y_value(format!("{val:.0}%"))
        } else {
            slider.a11y_value("Mixed")
        };
        col().size(240.0, 80.0).child(slider)
    }

    let mut rt = Runtime::new(f64::NAN, range_scene, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let (_, node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("opacity")).expect("opacity node");
    assert_eq!(node.numeric_value(), None, "NaN range value must omit AccessKit numeric_value");
    assert_eq!(node.min_numeric_value(), Some(0.0));
    assert_eq!(node.max_numeric_value(), Some(100.0));
    assert_eq!(node.numeric_value_step(), Some(5.0));
    assert_eq!(node.value(), Some("Mixed"));
    assert!(node.supports_action(Action::Increment));
    assert!(node.supports_action(Action::Decrement));
    assert!(node.supports_action(Action::SetValue));

    let json = rt.accessibility_json();
    let dumped = find(&json, "opacity").expect("dumped opacity node");
    assert_eq!(dumped["value"], "Mixed");
    assert_eq!(dumped["range"], rune_json::json!([null, 0.0, 100.0, 5.0]));

    // Updating to a finite value restores numeric_value in AccessKit and JSON.
    rt.update(|v, _| *v = 45.0);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_tree();
    let (_, node) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("opacity")).expect("opacity node");
    assert_eq!(node.numeric_value(), Some(45.0));
    assert_eq!(node.value(), Some("45%"));
    let json = rt.accessibility_json();
    let dumped = find(&json, "opacity").expect("dumped opacity node");
    assert_eq!(dumped["range"], rune_json::json!([45.0, 0.0, 100.0, 5.0]));
}
#[test]
fn busy_state_appears_in_accessibility_json_only_when_true() {
    fn busy_scene(busy: &bool, _: &mut Cx<bool>) -> El {
        col().w_full().size(200.0, 160.0)
            .child(
                el().key("list").role("list").label("Items").busy(*busy)
                    .size(100.0, 40.0)
                    .child(text("x")),
            )
            .child(
                col().key("clip-list").role("list").label("Clipped").busy(*busy)
                    .size(100.0, 40.0).scroll_xy()
                    .child(col().size(100.0, 120.0).child(text("y"))),
            )
            .child(
                el().key("plain").role("list").label("Plain")
                    .size(100.0, 40.0)
                    .child(text("p")),
            )
            .child(
                el().key("explicit-false").role("list").label("Plain").busy(false)
                    .size(100.0, 40.0)
                    .child(text("p")),
            )
    }

    let mut rt = Runtime::new(true, busy_scene, (200.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json = rt.accessibility_json();
    let list = find(&json, "list").expect("list node");
    assert_eq!(list["states"], rune_json::json!(["busy"]));

    let clip_list = find(&json, "clip-list").expect("clip-list node");
    assert_eq!(clip_list["states"], rune_json::json!(["busy", "clips"]));

    let plain = find(&json, "plain").expect("plain node");
    let explicit_false = find(&json, "explicit-false").expect("explicit-false node");
    assert!(plain.get("states").is_none(), "unset busy must omit states: {plain}");
    assert!(explicit_false.get("states").is_none(), "busy(false) must omit states: {explicit_false}");

    // Clearing busy removes "busy" from states and omits states when empty.
    rt.update(|busy, _| *busy = false);
    rt.frame(1.0 / 60.0);

    let json = rt.accessibility_json();
    let list = find(&json, "list").expect("list node after clear");
    assert!(list.get("states").is_none(), "cleared busy must omit empty states: {list}");
    let clip_list = find(&json, "clip-list").expect("clip-list node after clear");
    assert_eq!(clip_list["states"], rune_json::json!(["clips"]));
}

fn make_update(root: u64, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(root))),
        tree_id: TreeId::ROOT,
        focus: NodeId(root),
        kind: UpdateKind::Full,
    }
}

fn assert_keys_strictly_sorted(v: &Value) {
    let entries = v.as_object().expect("expected JSON object");
    assert!(
        entries.windows(2).all(|w| w[0].0 < w[1].0),
        "object keys must be unique and strictly sorted: {:?}",
        entries.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
    );
}

#[test]
fn dump_handles_deep_trees_computed_name_and_heading_spelling_without_stack_overflow() {
    const DEPTH: u64 = 20_000;

    // 1. Deep GenericContainer chain (20,000 nodes) dumps, serializes, and drops iteratively.
    let mut nodes = Vec::with_capacity(DEPTH as usize);
    for i in 1..DEPTH {
        let mut n = Node::new(Role::GenericContainer);
        n.set_children(vec![NodeId(i + 1)]);
        nodes.push((NodeId(i), n));
    }
    let mut leaf = Node::new(Role::Label);
    leaf.set_author_id("leaf");
    leaf.set_value("bottom");
    nodes.push((NodeId(DEPTH), leaf));

    let dumped = dump::json(&make_update(1, nodes), false);
    assert!(rune_json::to_string(&dumped).is_ok());
    let mut cur = &dumped;
    let mut steps = 0u64;
    while let Some(children) = cur.get("children").and_then(Value::as_array) {
        assert_keys_strictly_sorted(cur);
        assert_eq!(children.len(), 1);
        cur = &children[0];
        steps += 1;
    }
    assert_keys_strictly_sorted(cur);
    assert_eq!(steps, DEPTH - 1);
    assert_eq!(cur["key"], "leaf");
    assert_eq!(cur["name"], "bottom");

    // 2. Deep GenericContainer wrapper chain inside a Button resolves computed_name in pre-order.
    let mut btn_nodes = Vec::with_capacity(DEPTH as usize + 2);
    let mut btn = Node::new(Role::Button);
    btn.set_children(vec![NodeId(2)]);
    btn_nodes.push((NodeId(1), btn));
    for i in 2..DEPTH {
        let mut n = Node::new(Role::GenericContainer);
        n.set_children(vec![NodeId(i + 1)]);
        btn_nodes.push((NodeId(i), n));
    }
    let mut first = Node::new(Role::Label);
    first.set_value("alpha");
    let mut second = Node::new(Role::Label);
    second.set_value("omega");
    let mut last_gc = Node::new(Role::GenericContainer);
    last_gc.set_children(vec![NodeId(DEPTH + 1), NodeId(DEPTH + 2)]);
    btn_nodes.push((NodeId(DEPTH), last_gc));
    btn_nodes.push((NodeId(DEPTH + 1), first));
    btn_nodes.push((NodeId(DEPTH + 2), second));

    let btn_dumped = dump::json(&make_update(1, btn_nodes), false);
    assert_eq!(btn_dumped["name"], "alpha omega");

    // 3. Deep Heading chain aggregates misspelled TextRuns in pre-order without recursion or O(n^2).
    let mut h_nodes = Vec::with_capacity(DEPTH as usize + 2);
    for i in 1..DEPTH {
        let mut h = Node::new(Role::Heading);
        h.set_children(vec![NodeId(i + 1)]);
        h_nodes.push((NodeId(i), h));
    }
    let mut last_h = Node::new(Role::Heading);
    last_h.set_children(vec![NodeId(DEPTH + 1), NodeId(DEPTH + 2)]);
    h_nodes.push((NodeId(DEPTH), last_h));
    let mut err1 = Node::new(Role::TextRun);
    err1.set_value("wrnog");
    err1.set_is_spelling_error();
    let mut err2 = Node::new(Role::TextRun);
    err2.set_value("tpyo");
    err2.set_is_spelling_error();
    h_nodes.push((NodeId(DEPTH + 1), err1));
    h_nodes.push((NodeId(DEPTH + 2), err2));

    let h_dumped = dump::json(&make_update(1, h_nodes), false);
    assert_eq!(h_dumped["spellingErrors"], rune_json::json!(["wrnog", "tpyo"]));
    let mut h_cur = &h_dumped;
    let mut h_steps = 0u64;
    while let Some(children) = h_cur.get("children").and_then(Value::as_array) {
        assert_eq!(children.len(), 1);
        h_cur = &children[0];
        h_steps += 1;
    }
    assert_eq!(h_steps, DEPTH - 1);
    assert_eq!(h_cur["spellingErrors"], rune_json::json!(["wrnog", "tpyo"]));
}

#[test]
fn dump_terminates_cleanly_on_self_and_two_node_cycles() {
    // 1. Self-cycle on root node.
    let mut self_node = Node::new(Role::GenericContainer);
    self_node.set_author_id("self");
    self_node.set_children(vec![NodeId(1)]);
    let self_dumped = dump::json(&make_update(1, vec![(NodeId(1), self_node)]), false);
    assert_eq!(self_dumped["key"], "self");
    assert!(self_dumped.get("children").is_none());

    // 2. Two-node cycle between Button and GenericContainer with a valid Label leaf.
    let mut a = Node::new(Role::Button);
    a.set_author_id("a");
    a.set_children(vec![NodeId(2)]);
    let mut b = Node::new(Role::GenericContainer);
    b.set_author_id("b");
    b.set_children(vec![NodeId(1), NodeId(3)]);
    let mut c = Node::new(Role::Label);
    c.set_author_id("c");
    c.set_value("ok");
    let two_dumped = dump::json(&make_update(1, vec![(NodeId(1), a), (NodeId(2), b), (NodeId(3), c)]), false);
    assert_eq!(two_dumped["key"], "a");
    assert_eq!(two_dumped["name"], "ok");
    let b_node = &two_dumped["children"].as_array().expect("a children")[0];
    assert_eq!(b_node["key"], "b");
    let b_children = b_node["children"].as_array().expect("b children");
    assert_eq!(b_children.len(), 1);
    assert_eq!(b_children[0]["key"], "c");

    // 3. Two-node Heading cycle does not loop in spelling_errors.
    let mut h1 = Node::new(Role::Heading);
    h1.set_children(vec![NodeId(2)]);
    let mut h2 = Node::new(Role::Heading);
    h2.set_children(vec![NodeId(1), NodeId(3)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("mispelled");
    run.set_is_spelling_error();
    let h_dumped = dump::json(&make_update(1, vec![(NodeId(1), h1), (NodeId(2), h2), (NodeId(3), run)]), false);
    assert_eq!(h_dumped["spellingErrors"], rune_json::json!(["mispelled"]));

    // 4. Self-referencing GenericContainer root in visible_descendant_text does not loop or duplicate.
    let mut gc = Node::new(Role::GenericContainer);
    gc.set_children(vec![NodeId(1), NodeId(2)]);
    let mut lbl = Node::new(Role::Label);
    lbl.set_value("once");
    let mut map: FxMap<u64, &Node> = FxMap::default();
    map.insert(1, &gc);
    map.insert(2, &lbl);
    assert_eq!(dump::visible_descendant_text(&map, &gc, None).as_deref(), Some("once"));
}

#[test]
fn dump_normalizes_non_finite_floats_and_omits_all_non_finite_range() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);

    let mut mixed = Node::new(Role::Slider);
    mixed.set_author_id("mixed");
    mixed.set_bounds(Rect::new(f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX));
    mixed.set_scroll_x(f64::MAX);
    mixed.set_scroll_y(f64::NEG_INFINITY);
    mixed.set_scroll_y_max(f64::NAN);
    mixed.set_numeric_value(f64::NAN);
    mixed.set_min_numeric_value(0.0);
    mixed.set_max_numeric_value(f64::INFINITY);
    mixed.set_numeric_value_step(f64::NEG_INFINITY);

    let mut all_bad = Node::new(Role::Slider);
    all_bad.set_author_id("all-bad");
    all_bad.set_numeric_value(f64::NAN);
    all_bad.set_min_numeric_value(f64::NEG_INFINITY);
    all_bad.set_max_numeric_value(f64::INFINITY);
    all_bad.set_numeric_value_step(f64::NAN);

    let mut overflow = Node::new(Role::Slider);
    overflow.set_author_id("overflow");
    overflow.set_bounds(Rect::new(10.0, 20.0, 30.25, f64::MAX));
    overflow.set_scroll_x(1.24);
    overflow.set_scroll_y(f64::MAX);
    overflow.set_scroll_y_max(50.0);

    let dumped = dump::json(
        &make_update(1, vec![(NodeId(1), root), (NodeId(2), mixed), (NodeId(3), all_bad), (NodeId(4), overflow)]),
        false,
    );
    assert!(rune_json::to_string(&dumped).is_ok(), "dump::json output must serialize strictly");
    assert!(rune_json::to_string_pretty(&dumped).is_ok());

    let mixed_j = find(&dumped, "mixed").expect("mixed node");
    assert_eq!(mixed_j["bounds"], rune_json::json!([null, null, null, null]));
    assert_eq!(mixed_j["scroll"], rune_json::json!([null, null, null]));
    assert_eq!(mixed_j["range"], rune_json::json!([null, 0.0, null, null]));

    let all_bad_j = find(&dumped, "all-bad").expect("all-bad node");
    assert!(all_bad_j.get("range").is_none(), "all-non-finite range must be omitted: {all_bad_j}");

    let overflow_j = find(&dumped, "overflow").expect("overflow node");
    assert_eq!(overflow_j["bounds"], rune_json::json!([10.0, 20.0, 20.3, null]));
    assert_eq!(overflow_j["scroll"], rune_json::json!([1.2, null, 50.0]));
}

#[test]
fn json_redacted_strips_sensitive_fields_and_keeps_structural_identifiers_and_siblings() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(2), NodeId(4)]);

    let mut sec = Node::new(Role::Slider);
    sec.set_author_id("secret-parent");
    sec.set_role_description("secret pin pad");
    sec.set_label("secret label");
    sec.set_value("9999");
    sec.set_description("secret desc");
    sec.set_placeholder("enter pin");
    sec.set_language("en");
    sec.set_url("https://secret.example");
    sec.set_keyboard_shortcut("Ctrl+Alt+S");
    sec.set_numeric_value(42.0);
    sec.set_min_numeric_value(0.0);
    sec.set_max_numeric_value(99.0);
    sec.set_numeric_value_step(1.0);
    sec.set_custom_actions(vec![CustomAction { id: 7, description: "Reveal token".to_owned() }]);
    sec.set_bounds(Rect::new(1.0, 2.0, 51.0, 22.0));
    sec.set_is_spelling_error();
    sec.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(3), character_index: 0 },
        focus: TextPosition { node: NodeId(3), character_index: 2 },
    });
    sec.set_controls(vec![NodeId(4)]);
    sec.set_children(vec![NodeId(3)]);

    let mut child = Node::new(Role::TextRun);
    child.set_author_id("secret-child");
    child.set_role_description("secret run role");
    child.set_value("hunter2");
    child.set_character_lengths([1u8; 7]);
    child.set_keyboard_shortcut("Ctrl+X");
    child.set_custom_actions(vec![CustomAction { id: 8, description: "Copy secret".to_owned() }]);
    child.set_is_spelling_error();
    child.set_bounds(Rect::new(3.0, 4.0, 13.0, 14.0));

    let mut sibling = Node::new(Role::Slider);
    sibling.set_author_id("public-sibling");
    sibling.set_role_description("volume dial");
    sibling.set_label("Volume");
    sibling.set_keyboard_shortcut("Alt+V");
    sibling.set_numeric_value(5.0);
    sibling.set_min_numeric_value(0.0);
    sibling.set_max_numeric_value(10.0);
    sibling.set_numeric_value_step(1.0);
    sibling.set_custom_actions(vec![CustomAction { id: 9, description: "Mute".to_owned() }]);
    sibling.set_bounds(Rect::new(0.0, 30.0, 80.0, 50.0));

    let mut secure = FxSet::default();
    secure.insert(2);

    let dumped = dump::json_redacted(
        &make_update(1, vec![(NodeId(1), root), (NodeId(2), sec), (NodeId(3), child), (NodeId(4), sibling)]),
        true,
        &secure,
    );

    let sec_j = find(&dumped, "secret-parent").expect("secret-parent kept");
    assert_keys_strictly_sorted(sec_j);
    assert_eq!(sec_j["key"], "secret-parent");
    assert_eq!(sec_j["role"], "slider");
    assert_eq!(sec_j["bounds"], rune_json::json!([1.0, 2.0, 50.0, 20.0]));
    assert_eq!(sec_j["controls"], rune_json::json!(["public-sibling"]));
    for stripped in [
        "roleDescription", "name", "value", "description", "placeholder", "language",
        "range", "shortcut", "url", "customActions", "selection", "chars", "spellingErrors", "states",
    ] {
        assert!(sec_j.get(stripped).is_none(), "secure node leaked {stripped:?}: {sec_j}");
    }

    let child_j = find(&dumped, "secret-child").expect("secret-child kept");
    assert_keys_strictly_sorted(child_j);
    assert_eq!(child_j["key"], "secret-child");
    assert!(child_j.get("role").is_some());
    assert_eq!(child_j["bounds"], rune_json::json!([3.0, 4.0, 10.0, 10.0]));
    for stripped in ["roleDescription", "name", "value", "shortcut", "customActions", "chars", "states"] {
        assert!(child_j.get(stripped).is_none(), "secure descendant leaked {stripped:?}: {child_j}");
    }

    let pub_j = find(&dumped, "public-sibling").expect("public-sibling kept");
    assert_keys_strictly_sorted(pub_j);
    assert_eq!(pub_j["roleDescription"], "volume dial");
    assert_eq!(pub_j["name"], "Volume");
    assert_eq!(pub_j["shortcut"], "Alt+V");
    assert_eq!(pub_j["range"], rune_json::json!([5.0, 0.0, 10.0, 1.0]));
    assert_eq!(pub_j["customActions"], rune_json::json!([{ "description": "Mute", "id": 9 }]));

    let encoded = rune_json::to_string(&dumped).expect("serialize redacted tree");
    for needle in [
        "secret pin pad", "secret label", "9999", "secret desc", "enter pin",
        "secret.example", "Ctrl+Alt+S", "Reveal token", "secret run role", "hunter2",
        "Ctrl+X", "Copy secret",
    ] {
        assert!(!encoded.contains(needle), "redacted JSON leaked {needle:?}: {encoded}");
    }
}

#[test]
fn computed_name_and_visible_descendant_text_skip_empty_parts() {
    let mut btn = Node::new(Role::Button);
    btn.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);
    let mut empty_lbl = Node::new(Role::Label);
    empty_lbl.set_value("");
    let mut name = Node::new(Role::Label);
    name.set_value("lovervoid888");
    let mut empty_img = Node::new(Role::Image);
    empty_img.set_label("");
    let mut drops = Node::new(Role::Label);
    drops.set_value("3 Drops");
    let mut trailing_empty = Node::new(Role::Label);
    trailing_empty.set_value("");

    let mut map: FxMap<u64, &Node> = FxMap::default();
    map.insert(1, &btn);
    map.insert(2, &empty_lbl);
    map.insert(3, &name);
    map.insert(4, &empty_img);
    map.insert(5, &drops);
    map.insert(6, &trailing_empty);

    assert_eq!(
        dump::visible_descendant_text(&map, &btn, None).as_deref(),
        Some("lovervoid888 3 Drops"),
    );
    assert_eq!(
        dump::computed_name(&map, &btn, None).as_deref(),
        Some("lovervoid888 3 Drops"),
    );

    let mut all_empty = Node::new(Role::Button);
    all_empty.set_children(vec![NodeId(2), NodeId(4)]);
    map.insert(7, &all_empty);
    assert_eq!(dump::visible_descendant_text(&map, &all_empty, None), None);
    assert_eq!(dump::computed_name(&map, &all_empty, None), None);
}
