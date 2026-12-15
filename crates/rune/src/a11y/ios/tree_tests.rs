use std::sync::Arc;

use rune_a11y::{Action, CustomAction, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};

use super::IosTreeState;
use crate::a11y::ios::{IosAdapter, IosTraits, traits_for_node};
use crate::{
    Cx, El, Env, Icon, InlineIcon, Link, PositionedText, Runtime, TextEdit, TextStyle, Waker, col,
    el, positioned_text, text, text_input,
};

const INLINE_GLOBE: Icon = Icon { name: "globe", view: 16.0, body: "" };

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn build_positioned_lines(lines: &[(&str, f32, f32, f32, f32)]) -> PositionedText {
    let mut s = String::new();
    let mut rects = Vec::new();
    for (idx, &(line, x0, y, cw, ch)) in lines.iter().enumerate() {
        let mut cx = x0;
        for c in line.chars() {
            s.push(c);
            rects.push([cx, y, cw, ch]);
            cx += cw;
        }
        if idx + 1 < lines.len() {
            s.push('\n');
            rects.push([0.0; 4]);
        }
    }
    PositionedText::new(s, rects).view_box(400.0, 200.0)
}

fn rect_node(role: Role, label: Option<&str>, children: Vec<NodeId>, click: bool) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(Rect::new(0.0, 0.0, 100.0, 24.0));
    if let Some(l) = label {
        n.set_label(l);
    }
    if !children.is_empty() {
        n.set_children(children);
    }
    if click {
        n.add_action(Action::Click);
    }
    n
}

#[test]
fn deep_subtree_memoizes_interactive_descendants_linearly_and_preserves_leaves() {
    const DEPTH: u64 = 400;
    const BASE: u64 = 100; // Stay well clear of reserved ANNOUNCER (NodeId(3)).
    let root = NodeId(BASE);
    let top_id = NodeId(BASE + 1);

    // 1. Deep chain under an actionable ListItem above static leaf text: none has an interactive
    //    descendant, so the outermost actionable ListItem folds its whole subtree into one leaf.
    let mut nodes = Vec::with_capacity(DEPTH as usize + 2);
    let leaf_id = NodeId(BASE + DEPTH + 1);
    nodes.push((leaf_id, rect_node(Role::Label, Some("Leaf caption"), vec![], false)));
    for d in (BASE + 1..=BASE + DEPTH).rev() {
        let child = if d == BASE + DEPTH { leaf_id } else { NodeId(d + 1) };
        let (role, label, click) = if d == BASE + 1 {
            (Role::ListItem, Some("Row"), true)
        } else {
            (Role::GenericContainer, None, false)
        };
        nodes.push((NodeId(d), rect_node(role, label, vec![child], click)));
    }
    nodes.push((root, rect_node(Role::Window, None, vec![top_id], false)));

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, top_id);

    // Verify `has_interactive_descendant_cached` memoizes every visited node as `Some(false)`.
    let mut cache = rune_core::fx::FxHashMap::default();
    let shared = state.shared.as_ref().unwrap().read();
    let top = &shared.entry(top_id).unwrap().node;
    assert!(!super::IosWalker(&shared).has_interactive_descendant_cached(top_id.0, top, &mut cache));
    drop(shared);
    assert_eq!(cache.len(), DEPTH as usize + 1);
    assert!(cache.values().all(|v| *v == Some(false)));

    // 2. Replace the deepest leaf with an interactive Button: every ancestor ListItem now sees
    //    `Some(true)` in O(N) total and yields the deep Button as the interactive element.
    let mut nodes2 = Vec::with_capacity(DEPTH as usize + 2);
    nodes2.push((leaf_id, rect_node(Role::Button, Some("Deep action"), vec![], true)));
    for d in (BASE + 1..=BASE + DEPTH).rev() {
        let child = if d == BASE + DEPTH { leaf_id } else { NodeId(d + 1) };
        nodes2.push((NodeId(d), rect_node(Role::ListItem, None, vec![child], true)));
    }
    nodes2.push((root, rect_node(Role::Window, None, vec![top_id], false)));

    let _ = state.apply_update(&TreeUpdate {
        nodes: nodes2,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, leaf_id);
}

#[test]
fn cyclic_tree_updates_terminate_without_poisoning_interactive_descendant_cache() {
    let root = NodeId(100);
    let a = NodeId(101);
    let b = NodeId(102);

    // Case 1: Non-interactive cycle A <-> B terminates cleanly without stack overflow.
    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![a], false)),
            (a, rect_node(Role::Heading, Some("Header A"), vec![b], false)),
            (b, rect_node(Role::GenericContainer, None, vec![a], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, a);

    // Case 2: Cycle A (Button) -> B (Heading) -> A (Button): neither A nor B may get a poisoned
    // `Some(false)` entry when B queries `has_interactive_descendant_cached`.
    let mut state2 = IosTreeState::default();
    let _ = state2.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![a, b], false)),
            (a, rect_node(Role::Button, Some("Btn A"), vec![b], true)),
            (b, rect_node(Role::Heading, Some("Heading B"), vec![a], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });
    let mut cache = rune_core::fx::FxHashMap::default();
    let shared2 = state2.shared.as_ref().unwrap().read();
    let node_b = &shared2.entry(b).unwrap().node;
    assert!(super::IosWalker(&shared2).has_interactive_descendant_cached(b.0, node_b, &mut cache));
}

#[test]
fn prose_roles_with_inline_links_preserve_text_custom_actions_and_links_in_order() {
    struct ReaderState {
        page: PositionedText,
        link_range: std::ops::Range<usize>,
        next_clicks: usize,
        prev_clicks: usize,
        opened_links: Vec<String>,
    }

    fn view(s: &ReaderState, _cx: &mut Cx<ReaderState>) -> El {
        let pos_para = positioned_text(&s.page)
            .key("pos-para")
            .role("paragraph")
            .size(400.0, 60.0)
            .link(Link::new(s.link_range.clone(), "part-2"))
            .on_link(|st: &mut ReaderState, id, _| st.opened_links.push(id.to_owned()))
            .a11y_action("next", "Next page", |st: &mut ReaderState, _| st.next_clicks += 1)
            .a11y_action("prev", "Previous page", |st: &mut ReaderState, _| st.prev_clicks += 1);

        let rich_para = text("Read footnote 1 in context.")
            .key("rich-para")
            .role("paragraph")
            .link(Link::new(14..15, "fn-1"))
            .on_link(|st: &mut ReaderState, id, _| st.opened_links.push(id.to_owned()))
            .a11y_action("next", "Next page", |st: &mut ReaderState, _| st.next_clicks += 1);

        let quote = text("See the appendix for proofs.")
            .key("quote")
            .role("blockquote")
            .link(Link::new(8..16, "appendix"))
            .on_link(|st: &mut ReaderState, id, _| st.opened_links.push(id.to_owned()))
            .a11y_action("cite", "Copy citation", |st: &mut ReaderState, _| st.next_clicks += 1);

        let note = text("Note: open settings to adjust.")
            .key("note")
            .role("note")
            .link(Link::new(11..19, "settings"))
            .on_link(|st: &mut ReaderState, id, _| st.opened_links.push(id.to_owned()));

        let status = text("Saved draft. Undo now.")
            .key("status")
            .role("status")
            .link(Link::new(13..17, "undo"))
            .on_link(|st: &mut ReaderState, id, _| st.opened_links.push(id.to_owned()));

        col()
            .size(400.0, 400.0)
            .gap(8.0)
            .child(pos_para)
            .child(rich_para)
            .child(quote)
            .child(note)
            .child(status)
    }

    let page = build_positioned_lines(&[("Read the second part carefully.", 10.0, 10.0, 8.0, 16.0)]);
    let start = page.text().find("the second part").expect("link phrase");
    let end = start + "the second part".len();

    let mut rt = Runtime::new(
        ReaderState {
            page,
            link_range: start..end,
            next_clicks: 0,
            prev_clicks: 0,
            opened_links: Vec::new(),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Reader");
    let elems = adapter.elements();

    let summary: Vec<(Role, Option<&str>)> =
        elems.iter().map(|e| (e.role, e.label.as_deref())).collect();
    assert_eq!(
        summary,
        vec![
            (Role::Paragraph, Some("Read the second part carefully.")),
            (Role::Link, Some("the second part")),
            (Role::Paragraph, Some("Read footnote 1 in context.")),
            (Role::Link, Some("1")),
            (Role::Blockquote, Some("See the appendix for proofs.")),
            (Role::Link, Some("appendix")),
            (Role::Note, Some("Note: open settings to adjust.")),
            (Role::Link, Some("settings")),
            (Role::Status, Some("Saved draft. Undo now.")),
            (Role::Link, Some("Undo")),
        ]
    );

    // Every prose element keeps STATIC_TEXT and its custom actions.
    for idx in [0, 2, 4, 6, 8] {
        assert!(
            elems[idx].traits.contains(IosTraits::STATIC_TEXT),
            "element {idx} ({:?}) must carry STATIC_TEXT",
            elems[idx].role
        );
    }
    for idx in [1, 3, 5, 7, 9] {
        assert!(
            elems[idx].traits.contains(IosTraits::LINK),
            "inline link {idx} must carry LINK"
        );
    }

    let pos_el = elems[0].clone();
    let link_id = elems[1].node_id;
    let pos_action_names: Vec<&str> = pos_el.custom_actions.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(pos_action_names, vec!["Next page", "Previous page"]);
    let quote_el = elems[4].clone();
    assert_eq!(
        quote_el.custom_actions.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        vec!["Copy citation"]
    );

    // Dispatching both paragraph custom actions and its inline link works end-to-end.
    let next_req = adapter
        .custom_action(pos_el.node_id, pos_el.custom_actions[0].id)
        .expect("next page custom action");
    adapter.queue_action(next_req);
    assert!(adapter.receive(rt.core_mut(), "Reader"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.next_clicks, 1);

    let prev_req = adapter
        .custom_action(pos_el.node_id, pos_el.custom_actions[1].id)
        .expect("previous page custom action");
    adapter.queue_action(prev_req);
    assert!(adapter.receive(rt.core_mut(), "Reader"));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.prev_clicks, 1);

    let link_req = adapter.activate_action(link_id).expect("inline link activate");
    adapter.queue_action(link_req);
    assert!(adapter.receive(rt.core_mut(), "Reader"));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.opened_links, vec!["part-2"]);
}

#[test]
fn paragraph_with_text_run_or_value_prose_and_inline_link_preserves_paragraph_and_actions() {
    let root = NodeId(200);
    let para_runs_id = NodeId(201);
    let run_id = NodeId(202);
    let link1_id = NodeId(203);
    let para_val_id = NodeId(204);
    let link2_id = NodeId(205);

    let mut run = Node::new(Role::TextRun);
    run.set_value("Alpha beta");
    run.set_bounds(Rect::new(0.0, 0.0, 120.0, 20.0));

    let mut link1 = rect_node(Role::Link, Some("beta"), vec![], true);
    link1.set_bounds(Rect::new(50.0, 0.0, 40.0, 20.0));

    let mut para_runs = Node::new(Role::Paragraph);
    para_runs.set_bounds(Rect::new(0.0, 0.0, 120.0, 20.0));
    para_runs.set_children(vec![run_id, link1_id]);
    para_runs.add_action(Action::CustomAction);
    para_runs.set_custom_actions(vec![CustomAction { id: 1, description: "Next page".into() }]);

    let mut link2 = rect_node(Role::Link, Some("more"), vec![], true);
    link2.set_bounds(Rect::new(40.0, 30.0, 40.0, 20.0));

    let mut para_val = Node::new(Role::Paragraph);
    para_val.set_value("See more");
    para_val.set_bounds(Rect::new(0.0, 30.0, 120.0, 20.0));
    para_val.set_children(vec![link2_id]);

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![para_runs_id, para_val_id], false)),
            (para_runs_id, para_runs),
            (run_id, run),
            (link1_id, link1),
            (para_val_id, para_val),
            (link2_id, link2),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });

    let ids: Vec<NodeId> = state.elements().iter().map(|e| e.node_id).collect();
    assert_eq!(ids, vec![para_runs_id, link1_id, para_val_id, link2_id]);
    assert_eq!(state.elements()[0].label.as_deref(), Some("Alpha beta"));
    assert_eq!(state.elements()[0].value, None);
    assert_eq!(state.elements()[0].custom_actions.len(), 1);
    assert_eq!(state.elements()[0].custom_actions[0].name, "Next page");
    assert!(state.elements()[0].traits.contains(IosTraits::STATIC_TEXT));
    assert_eq!(state.elements()[1].label.as_deref(), Some("beta"));
    assert!(state.elements()[1].traits.contains(IosTraits::LINK));
    assert_eq!(state.elements()[2].label.as_deref(), Some("See more"));
    assert_eq!(state.elements()[2].value, None);
    assert_eq!(state.elements()[3].label.as_deref(), Some("more"));
}

#[test]
fn named_inline_icons_inside_label_heading_and_paragraph_are_preserved() {
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(400.0, 300.0)
            .gap(8.0)
            .child(
                text("Status ok")
                    .key("lbl")
                    .font(style)
                    .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE).label("Online")),
            )
            .child(
                text("Chapter 1")
                    .key("hdg")
                    .role("heading")
                    .font(style)
                    .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE).label("Bookmark")),
            )
            .child(
                text("Read more")
                    .key("para")
                    .role("paragraph")
                    .font(style)
                    .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE).label("Info"))
                    .a11y_action("next", "Next page", |_: &mut (), _| {}),
            )
            .child(
                text("Decorative icon")
                    .key("deco")
                    .role("paragraph")
                    .font(style)
                    .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE)),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Icons");

    let summary: Vec<(Role, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Role::Label, Some("Status ok")),
            (Role::Image, Some("Online")),
            (Role::Heading, Some("Chapter 1")),
            (Role::Image, Some("Bookmark")),
            (Role::Paragraph, Some("Read more")),
            (Role::Image, Some("Info")),
            (Role::Paragraph, Some("Decorative icon")),
        ]
    );
    assert!(adapter.elements()[1].traits.contains(IosTraits::IMAGE));
    assert!(adapter.elements()[3].traits.contains(IosTraits::IMAGE));
    assert!(adapter.elements()[4].traits.contains(IosTraits::STATIC_TEXT));
    assert_eq!(adapter.elements()[4].custom_actions.len(), 1);
    assert!(adapter.elements()[5].traits.contains(IosTraits::IMAGE));

    // Atomic controls (such as buttons) still fold child images into the single control.
    let root = NodeId(300);
    let btn_id = NodeId(301);
    let img_id = NodeId(302);
    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![btn_id], false)),
            (btn_id, rect_node(Role::Button, Some("Save"), vec![img_id], true)),
            (img_id, rect_node(Role::Image, Some("Floppy"), vec![], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });
    assert_eq!(state.elements().len(), 1);
    assert_eq!(state.elements()[0].node_id, btn_id);
}

#[test]
fn structural_containers_with_child_labels_and_links_do_not_double_read() {
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        let link = |k: &'static str, lbl: &'static str| {
            el().key(k)
                .role("link")
                .label(lbl)
                .size(80.0, 24.0)
                .focusable(true)
                .on_press(|_: &mut ()| {})
        };
        col()
            .size(400.0, 400.0)
            .gap(8.0)
            .child(
                col().role("paragraph")
                    .child(text("See "))
                    .child(link("l1", "Docs")),
            )
            .child(
                col().role("paragraph")
                    .label("Intro")
                    .child(text("Read "))
                    .child(link("l2", "Guide")),
            )
            .child(
                col().role("article")
                    .label("Post")
                    .child(text("Body"))
                    .child(link("l3", "More")),
            )
            .child(
                col().role("status")
                    .child(text("Saved"))
                    .child(
                        el().key("undo")
                            .role("button")
                            .label("Undo")
                            .size(80.0, 24.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Structural");

    let summary: Vec<(Role, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Role::Label, Some("See ")),
            (Role::Link, Some("Docs")),
            (Role::Label, Some("Read ")),
            (Role::Link, Some("Guide")),
            (Role::Label, Some("Body")),
            (Role::Link, Some("More")),
            (Role::Label, Some("Saved")),
            (Role::Button, Some("Undo")),
        ]
    );
}

#[test]
fn actionable_or_focused_child_labels_and_list_items_do_not_double_read() {
    // Direct tree: content-named Status -> clickable Label, Paragraph -> focused Label,
    // ListItem -> clickable ListItem, Paragraph -> focusable GenericContainer -> Label.
    let root = NodeId(400);
    let status_id = NodeId(401);
    let status_lbl_id = NodeId(402);
    let para_id = NodeId(403);
    let focused_lbl_id = NodeId(404);
    let outer_li_id = NodeId(405);
    let inner_li_id = NodeId(406);
    let wrap_para_id = NodeId(407);
    let gen_id = NodeId(408);
    let gen_lbl_id = NodeId(409);

    let mut focused_lbl = rect_node(Role::Label, None, vec![], false);
    focused_lbl.set_value("Focused body");

    let mut generic_node = rect_node(Role::GenericContainer, None, vec![gen_lbl_id], false);
    generic_node.add_action(Action::Focus);

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (
                root,
                rect_node(
                    Role::Window,
                    None,
                    vec![status_id, para_id, outer_li_id, wrap_para_id],
                    false,
                ),
            ),
            (status_id, rect_node(Role::Status, Some("Copied"), vec![status_lbl_id], false)),
            (status_lbl_id, rect_node(Role::Label, Some("Copied"), vec![], true)),
            (para_id, rect_node(Role::Paragraph, Some("Intro"), vec![focused_lbl_id], false)),
            (focused_lbl_id, focused_lbl),
            (outer_li_id, rect_node(Role::ListItem, Some("Outer"), vec![inner_li_id], false)),
            (inner_li_id, rect_node(Role::ListItem, Some("Inner"), vec![], true)),
            (wrap_para_id, rect_node(Role::Paragraph, Some("Wrap"), vec![gen_id], false)),
            (gen_id, generic_node),
            (gen_lbl_id, rect_node(Role::Label, Some("Inside group"), vec![], false)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: focused_lbl_id,
        kind: rune_a11y::UpdateKind::Full,
    });

    let summary: Vec<(NodeId, Role, Option<&str>)> = state
        .elements()
        .iter()
        .map(|e| (e.node_id, e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (status_lbl_id, Role::Label, Some("Copied")),
            (focused_lbl_id, Role::Label, Some("Focused body")),
            (inner_li_id, Role::ListItem, Some("Inner")),
            (gen_lbl_id, Role::Label, Some("Inside group")),
        ]
    );

    // End-to-end Runtime check: content-named `col().role("status")` wrapping focusable `text`.
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        col().size(300.0, 100.0).child(
            col().role("status")
                .child(text("Copied").focusable(true)),
        )
    }
    let mut rt = Runtime::new((), view, (300.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "ActionableChild");
    let rt_summary: Vec<(Role, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref()))
        .collect();
    assert_eq!(rt_summary, vec![(Role::Label, Some("Copied"))]);
}

#[test]
fn named_images_preserve_nested_interactive_links_both_top_level_and_inline() {
    let root = NodeId(500);
    let svg_id = NodeId(501);
    let svg_link_id = NodeId(502);
    let para_id = NodeId(503);
    let inline_img_id = NodeId(504);
    let nested_link_id = NodeId(505);
    let unnamed_canvas_id = NodeId(506);
    let canvas_link_id = NodeId(507);

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (
                root,
                rect_node(
                    Role::Window,
                    None,
                    vec![svg_id, para_id, unnamed_canvas_id],
                    false,
                ),
            ),
            (
                svg_id,
                rect_node(Role::SvgRoot, Some("Architecture diagram"), vec![svg_link_id], false),
            ),
            (svg_link_id, rect_node(Role::Link, Some("Open spec"), vec![], true)),
            (
                para_id,
                rect_node(
                    Role::Paragraph,
                    Some("Check warning before continuing."),
                    vec![inline_img_id],
                    false,
                ),
            ),
            (
                inline_img_id,
                rect_node(Role::Image, Some("Warning badge"), vec![nested_link_id], false),
            ),
            (nested_link_id, rect_node(Role::Link, Some("Details"), vec![], true)),
            (
                unnamed_canvas_id,
                rect_node(Role::Canvas, None, vec![canvas_link_id], false),
            ),
            (canvas_link_id, rect_node(Role::Link, Some("Canvas link"), vec![], true)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });

    let summary: Vec<(NodeId, Role, Option<&str>)> = state
        .elements()
        .iter()
        .map(|e| (e.node_id, e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (svg_id, Role::SvgRoot, Some("Architecture diagram")),
            (svg_link_id, Role::Link, Some("Open spec")),
            (para_id, Role::Paragraph, Some("Check warning before continuing.")),
            (inline_img_id, Role::Image, Some("Warning badge")),
            (nested_link_id, Role::Link, Some("Details")),
            (canvas_link_id, Role::Link, Some("Canvas link")),
        ]
    );
}

#[test]
fn mixed_inline_icons_and_links_emit_in_visual_reading_order() {
    // 1. Real Runtime: `a11y/text.rs` appends Link children before Image children, even when the
    //    inline icon precedes the link on the line. iOS VoiceOver must emit the icon first.
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(400.0, 100.0).child(
            text("Info then read Docs")
                .key("mixed")
                .role("paragraph")
                .font(style)
                .inline_icon(0, InlineIcon::glyph(&INLINE_GLOBE).label("Info"))
                .link(Link::new(15..19, "docs"))
                .on_link(|_: &mut (), _, _| {}),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "MixedOrder");

    let summary: Vec<(Role, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Role::Paragraph, Some("Info then read Docs")),
            (Role::Image, Some("Info")),
            (Role::Link, Some("Docs")),
        ]
    );

    // 2. Multi-line direct tree with vertically centered icons on both lines + absent-bounds case.
    let root = NodeId(600);
    let multi_id = NodeId(601);
    let l0_link = NodeId(602);
    let l1_link = NodeId(603);
    let l0_icon = NodeId(604);
    let l1_icon = NodeId(605);
    let no_bounds_para = NodeId(606);
    let nb_link = NodeId(607);
    let nb_icon = NodeId(608);

    let bounded = |role: Role, label: &str, r: Rect, click: bool| {
        let mut n = Node::new(role);
        n.set_label(label);
        n.set_bounds(r);
        if click {
            n.add_action(Action::Click);
        }
        n
    };

    let mut multi = bounded(Role::Paragraph, "Multi-line prose", Rect::new(0.0, 10.0, 200.0, 40.0), false);
    multi.set_children(vec![l0_link, l1_link, l0_icon, l1_icon]);

    let mut nb_l = Node::new(Role::Link);
    nb_l.set_label("First");
    nb_l.add_action(Action::Click);
    let mut nb_i = Node::new(Role::Image);
    nb_i.set_label("Second");
    let mut nb_p = bounded(Role::Paragraph, "No child bounds", Rect::new(0.0, 60.0, 200.0, 20.0), false);
    nb_p.set_children(vec![nb_link, nb_icon]);

    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![multi_id, no_bounds_para], false)),
            (multi_id, multi),
            (l0_link, bounded(Role::Link, "line0-link", Rect::new(60.0, 10.0, 50.0, 20.0), true)),
            (l1_link, bounded(Role::Link, "line1-link", Rect::new(0.0, 30.0, 50.0, 20.0), true)),
            (l0_icon, bounded(Role::Image, "line0-icon", Rect::new(0.0, 13.0, 14.0, 14.0), false)),
            (l1_icon, bounded(Role::Image, "line1-icon", Rect::new(60.0, 33.0, 14.0, 14.0), false)),
            (no_bounds_para, nb_p),
            (nb_link, nb_l),
            (nb_icon, nb_i),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });

    let labels: Vec<Option<&str>> = state.elements().iter().map(|e| e.label.as_deref()).collect();
    assert_eq!(
        labels,
        vec![
            Some("Multi-line prose"),
            Some("line0-icon"),
            Some("line0-link"),
            Some("line1-link"),
            Some("line1-icon"),
            Some("No child bounds"),
            Some("First"),
            Some("Second"),
        ]
    );
}

#[test]
fn text_input_role_traits_matrix_covers_all_nine_input_roles() {
    let cases: &[(Role, IosTraits)] = &[
        (Role::TextInput, IosTraits::TEXT_ENTRY),
        (Role::MultilineTextInput, IosTraits::TEXT_ENTRY),
        (Role::EmailInput, IosTraits::TEXT_ENTRY),
        (Role::NumberInput, IosTraits::TEXT_ENTRY),
        (Role::PhoneNumberInput, IosTraits::TEXT_ENTRY),
        (Role::UrlInput, IosTraits::TEXT_ENTRY),
        (Role::EditableComboBox, IosTraits::TEXT_ENTRY),
        (Role::SearchInput, IosTraits::TEXT_ENTRY.union(IosTraits::SEARCH_FIELD)),
        (Role::PasswordInput, IosTraits::TEXT_ENTRY.union(IosTraits::SECURE_TEXT_FIELD)),
    ];
    for &(role, expected) in cases {
        let mut node = Node::new(role);
        assert_eq!(traits_for_node(&node), expected, "plain role {role:?}");
        node.add_action(Action::Click);
        assert_eq!(traits_for_node(&node), expected, "clickable role {role:?}");
        assert!(!traits_for_node(&node).contains(IosTraits::BUTTON), "role {role:?}");
    }
}

#[test]
fn text_input_editability_and_password_value_redaction_matrix() {
    let (root, t_edit, t_ro, t_dis) = (NodeId(700), NodeId(701), NodeId(702), NodeId(703));
    let (pw_edit, pw_ro, pw_dis, search, btn) =
        (NodeId(704), NodeId(705), NodeId(706), NodeId(707), NodeId(708));
    let field = |role: Role, label: &str, value: &str, ro: bool, dis: bool| {
        let mut n = rect_node(role, Some(label), vec![], false);
        n.set_value(value);
        n.add_action(Action::Focus);
        if ro { n.set_read_only(); }
        if dis { n.set_disabled(); }
        n
    };
    let mut state = IosTreeState::default();
    let _ = state.apply_update(&TreeUpdate {
        nodes: vec![
            (root, rect_node(Role::Window, None, vec![t_edit, t_ro, t_dis, pw_edit, pw_ro, pw_dis, search, btn], false)),
            (t_edit, field(Role::TextInput, "Name", "Ada", false, false)),
            (t_ro, field(Role::TextInput, "Readonly", "Fixed", true, false)),
            (t_dis, field(Role::TextInput, "Disabled", "Off", false, true)),
            (pw_edit, field(Role::PasswordInput, "Password", "hunter2", false, false)),
            (pw_ro, field(Role::PasswordInput, "Locked PW", "hunter2", true, false)),
            (pw_dis, field(Role::PasswordInput, "Disabled PW", "hunter2", false, true)),
            (search, field(Role::SearchInput, "Search", "rune", false, false)),
            (btn, rect_node(Role::Button, Some("Submit"), vec![], true)),
        ],
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus: root,
        kind: rune_a11y::UpdateKind::Full,
    });

    let pw = IosTraits::TEXT_ENTRY.union(IosTraits::SECURE_TEXT_FIELD);
    let expected: &[(NodeId, IosTraits, bool, bool, Option<&str>)] = &[
        (t_edit, IosTraits::TEXT_ENTRY, true, true, Some("Ada")),
        (t_ro, IosTraits::TEXT_ENTRY, false, true, Some("Fixed")),
        (t_dis, IosTraits::TEXT_ENTRY.union(IosTraits::NOT_ENABLED), false, false, Some("Off")),
        (pw_edit, pw, true, true, None),
        (pw_ro, pw, false, true, None),
        (pw_dis, pw.union(IosTraits::NOT_ENABLED), false, false, None),
        (search, IosTraits::TEXT_ENTRY.union(IosTraits::SEARCH_FIELD), true, true, Some("rune")),
        (btn, IosTraits::BUTTON, false, true, None),
    ];
    for &(id, traits, editable, activatable, value) in expected {
        let el = state.elements().iter().find(|e| e.node_id == id).expect("exported element");
        assert_eq!(el.traits, traits, "traits for {id:?}");
        assert_eq!(el.editable, editable, "editable for {id:?}");
        assert_eq!(el.activatable, activatable, "activatable for {id:?}");
        assert_eq!(el.value.as_deref(), value, "value for {id:?}");
    }
}

#[test]
fn runtime_text_inputs_sync_traits_and_editability_to_ios_adapter() {
    struct Form {
        single: TextEdit,
        multi: TextEdit,
        secret_edit: TextEdit,
        secret_ro: TextEdit,
        search: TextEdit,
    }
    fn view(s: &Form, _cx: &mut Cx<Form>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(360.0, 320.0)
            .child(text_input(&s.single, style).key("single").single_line().label("Username").size(200.0, 32.0).on_edit(|f: &mut Form| &mut f.single))
            .child(text_input(&s.multi, style).key("multi").label("Bio").size(200.0, 64.0).on_edit(|f: &mut Form| &mut f.multi))
            .child(text_input(&s.secret_edit, style).key("pw-edit").single_line().secure().label("Password").size(200.0, 32.0).on_edit(|f: &mut Form| &mut f.secret_edit))
            .child(text_input(&s.secret_ro, style).key("pw-ro").single_line().secure().label("Recovery key").size(200.0, 32.0))
            .child(text_input(&s.search, style).key("search").single_line().role("searchbox").label("Find").size(200.0, 32.0).on_edit(|f: &mut Form| &mut f.search))
            .child(text("Help note").key("note").font(style))
            .child(el().key("submit").role("button").label("Submit").size(100.0, 32.0).on_press(|_: &mut Form| {}))
    }

    let state = Form {
        single: TextEdit::new("Ada"),
        multi: TextEdit::new("Line one\nLine two"),
        secret_edit: TextEdit::new("hunter2").secure(),
        secret_ro: TextEdit::new("readonly-secret").secure(),
        search: TextEdit::new("rune"),
    };
    let mut rt = Runtime::new(state, view, (360.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "TextInputs");

    let pw = IosTraits::TEXT_ENTRY.union(IosTraits::SECURE_TEXT_FIELD);
    let expected: &[(&str, Role, IosTraits, bool, Option<&str>)] = &[
        ("single", Role::TextInput, IosTraits::TEXT_ENTRY, true, Some("Ada")),
        ("multi", Role::MultilineTextInput, IosTraits::TEXT_ENTRY, true, Some("Line one\nLine two")),
        ("pw-edit", Role::PasswordInput, pw, true, None),
        ("pw-ro", Role::PasswordInput, pw, false, None),
        ("search", Role::SearchInput, IosTraits::TEXT_ENTRY.union(IosTraits::SEARCH_FIELD), true, Some("rune")),
        ("note", Role::Label, IosTraits::STATIC_TEXT, false, None),
        ("submit", Role::Button, IosTraits::BUTTON, false, None),
    ];
    for &(key, role, traits, editable, value) in expected {
        let el = adapter.elements().iter().find(|e| e.identifier.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"));
        assert_eq!(adapter.element_by_node(el.node_id), Some(el), "lookup for {key}");
        assert_eq!(el.role, role, "role for {key}");
        assert_eq!(el.traits, traits, "traits for {key}");
        assert_eq!(el.editable, editable, "editable for {key}");
        assert_eq!(el.value.as_deref(), value, "value for {key}");
    }
}
