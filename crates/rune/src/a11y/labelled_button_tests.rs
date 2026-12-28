//! Tests for [`Cx::labelled_buttons_keep_text`] in the native accessibility tree and incremental
//! walk cache.

use rune_a11y::{Node, NodeId, Role, TreeUpdate};
use rune_core::fx::{FxHashMap, FxHashSet};

use crate::{AccessibilityLink, Cx, El, Env, Runtime, col, memo, row, text};

use super::tests_support::{ak_node, find};

#[derive(Default)]
struct TreeMirror {
    root: Option<NodeId>,
    nodes: FxHashMap<NodeId, Node>,
}

impl TreeMirror {
    fn apply(&mut self, update: TreeUpdate) {
        if let Some(info) = update.tree {
            self.root = Some(info.root);
            self.nodes.clear();
        }
        for (id, node) in update.nodes {
            self.nodes.insert(id, node);
        }
        let mut live = FxHashSet::default();
        let mut stack: Vec<NodeId> = self.root.into_iter().collect();
        while let Some(id) = stack.pop() {
            if !live.insert(id) {
                continue;
            }
            if let Some(node) = self.nodes.get(&id) {
                stack.extend(node.children().iter().copied());
            }
        }
        self.nodes.retain(|id, _| live.contains(id));
    }

    fn assert_matches_full<S: 'static>(&self, rt: &Runtime<S>, context: &str) {
        let whole = rt.accessibility_tree();
        assert_eq!(self.nodes.len(), whole.nodes.len(), "{context}: node count diverged");
        for (id, expected) in &whole.nodes {
            assert_eq!(
                self.nodes.get(id),
                Some(expected),
                "{context}: node {id:?} (key={:?}) diverged",
                expected.author_id()
            );
        }
    }
}

#[test]
fn labelled_button_drops_extra_text_by_default() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("agent")
            .role("button")
            .label("Fix the uploader")
            .size(300.0, 40.0)
            .on_press(|_: &mut ()| {})
            .child(text("Fix the uploader").key("title"))
            .child(text("5m").key("age"))
    }

    let mut rt = Runtime::new((), view, (300.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json = rt.accessibility_json();
    let btn = find(&json, "agent").expect("agent button");
    assert_eq!(btn["name"].as_str(), Some("Fix the uploader"));
    assert!(btn["children"].as_array().is_none_or(|c| c.is_empty()), "{json}");
    assert!(!json.to_string().contains("5m"), "{json}");
}

#[test]
fn labelled_buttons_keep_only_unrepeated_visible_text_when_opted_in() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.labelled_buttons_keep_text();
        col()
            .size(320.0, 240.0)
            .child(
                row()
                    .key("agent")
                    .role("button")
                    .label("Fix the uploader")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut ()| {})
                    .child(
                        row()
                            .child(text("Fix the uploader").key("title"))
                            .child(text("5m").key("age"))
                            .child(text("hidden-note").key("hid").a11y_hidden()),
                    ),
            )
            .child(text("Deploy").key("ext"))
            .child(
                row()
                    .key("by-btn")
                    .role("button")
                    .labelled_by("ext")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Deploy").key("by-title"))
                    .child(text("2m").key("by-age")),
            )
            .child(
                row()
                    .key("def-btn")
                    .role("button")
                    .default_button()
                    .label("Ship")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Ship").key("def-title"))
                    .child(text("now").key("def-age")),
            )
            .child(
                row()
                    .key("plain")
                    .role("button")
                    .size(300.0, 40.0)
                    .on_press(|_: &mut ()| {})
                    .child(text("Open").key("plain-title"))
                    .child(text("3m").key("plain-age")),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let json = rt.accessibility_json();
    let btn = find(&json, "agent").expect("agent button");
    assert_eq!(btn["name"].as_str(), Some("Fix the uploader"));
    let kids = btn["children"].as_array().expect("agent keeps age child");
    assert_eq!(kids.len(), 1, "{btn}");
    assert_eq!(kids[0]["key"].as_str(), Some("age"));
    assert_eq!(kids[0]["name"].as_str(), Some("5m"));
    assert!(find(&json, "title").is_none(), "label text must not repeat: {json}");
    assert!(find(&json, "hid").is_none(), "a11y_hidden text must stay hidden: {json}");

    let tree = rt.accessibility_tree();
    let (_, age) = ak_node(&tree, "age");
    assert_eq!(age.role(), Role::Label);

    let by_btn = find(&json, "by-btn").expect("labelled_by button");
    assert_eq!(by_btn["name"].as_str(), Some("Deploy"));
    let by_kids = by_btn["children"].as_array().expect("labelled_by keeps age");
    assert_eq!(by_kids.len(), 1, "{by_btn}");
    assert_eq!(by_kids[0]["name"].as_str(), Some("2m"));

    let def_btn = find(&json, "def-btn").expect("default button");
    assert_eq!(def_btn["name"].as_str(), Some("Ship"));
    let def_kids = def_btn["children"].as_array().expect("default button keeps age");
    assert_eq!(def_kids.len(), 1, "{def_btn}");
    assert_eq!(def_kids[0]["name"].as_str(), Some("now"));

    // AccessKit names unlabelled buttons from their child text nodes (NAMED_BY_BRIDGE), so
    // an unlabelled button keeps its text children with no explicit label of its own.
    let (_, plain) = ak_node(&tree, "plain");
    assert_eq!(plain.label(), None, "unlabelled button is named by the bridge from its children");
    assert_eq!(plain.children().len(), 2, "unlabelled button keeps its text children for naming");
}

#[test]
fn toggling_labelled_buttons_keep_text_invalidates_incremental_walk_cache() {
    struct S {
        keep: bool,
        age: &'static str,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        if s.keep {
            cx.labelled_buttons_keep_text();
        }
        let age = s.age;
        col().size(300.0, 80.0).child(memo("agent", age, move || {
            row()
                .role("button")
                .label("Fix the uploader")
                .size(300.0, 40.0)
                .on_press(|_: &mut S| {})
                .child(text("Fix the uploader").key("title"))
                .child(text(age).key("age"))
        }))
    }

    let mut rt = Runtime::new(S { keep: false, age: "5m" }, view, (300.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let mut mirror = TreeMirror::default();
    mirror.apply(link.service(&mut rt, "Window").expect("initial update"));
    mirror.assert_matches_full(&rt, "initial (off)");

    rt.update(|s, _| s.keep = true);
    rt.frame(0.0);
    mirror.apply(link.service(&mut rt, "Window").expect("update when enabled"));
    mirror.assert_matches_full(&rt, "enabled");
    assert!(find(&rt.accessibility_json(), "age").is_some());

    rt.update(|s, _| s.age = "6m");
    rt.frame(0.0);
    mirror.apply(link.service(&mut rt, "Window").expect("update when age changes"));
    mirror.assert_matches_full(&rt, "age updated");
    let json = rt.accessibility_json();
    assert_eq!(find(&json, "agent").unwrap()["name"].as_str(), Some("Fix the uploader"));
    assert_eq!(find(&json, "age").unwrap()["name"].as_str(), Some("6m"));

    rt.update(|s, _| s.keep = false);
    rt.frame(0.0);
    mirror.apply(link.service(&mut rt, "Window").expect("update when disabled"));
    mirror.assert_matches_full(&rt, "disabled");
    assert!(find(&rt.accessibility_json(), "age").is_none());
}
