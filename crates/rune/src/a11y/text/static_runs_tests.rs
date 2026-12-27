//! Tests for gating eager `Role::TextRun` expansion on non-editable static selectable text via
//! `Runtime::{a11y_expand_static_text_runs, set_a11y_expand_static_text_runs}` (`#9737`).

use rune_a11y::{Affine, Node as AkNode, NodeId as AkId, Role, TreeUpdate};

use crate::{
    Cx, El, Env, Key, KeyEvent, Link, LiveRegion, Mods, Runtime, TextEdit, col, el, memo, rich,
    row, text, text_input,
};

fn find_by_key<'a>(tree: &'a TreeUpdate, key: &str) -> (AkId, &'a AkNode) {
    tree.nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
}

fn count_descendant_role(tree: &TreeUpdate, id: AkId, role: Role) -> usize {
    let Some((_, node)) = tree.nodes.iter().find(|(nid, _)| *nid == id) else {
        return 0;
    };
    let mut count = 0;
    for &cid in node.children() {
        if let Some((_, child)) = tree.nodes.iter().find(|(nid, _)| *nid == cid) {
            if child.role() == role {
                count += 1;
            }
            count += count_descendant_role(tree, cid, role);
        }
    }
    count
}

fn effective_bounds(node: &AkNode) -> [f64; 4] {
    let r = node.bounds().expect("node bounds");
    let c = node.transform().copied().unwrap_or(Affine::IDENTITY).as_coeffs();
    [r.x0 + c[4], r.y0 + c[5], r.x1 + c[4], r.y1 + c[5]]
}

struct App {
    edit: TextEdit,
}

fn view_app(s: &App, _: &mut Cx<App>) -> El {
    col()
        .key("root")
        .size(600.0, 300.0)
        .child(
            text("Hello selectable world")
                .key("static")
                .selectable(true)
                .size(300.0, 30.0),
        )
        .child(
            rich("Read docs now", vec![])
                .key("linked")
                .selectable(true)
                .link(Link::new(5..9, "https://example.com"))
                .on_link(|_: &mut App, _, _| {})
                .w(300.0),
        )
        .child(
            text_input(&s.edit, crate::tok::type_::BODY)
                .key("input")
                .label("Prompt")
                .w(300.0)
                .on_edit(|s: &mut App| &mut s.edit),
        )
}

fn make_app_runtime() -> Runtime<App> {
    let mut edit = TextEdit::new("Draft reply");
    edit.focused = true;
    edit.set_caret(5);
    let mut rt = Runtime::new(App { edit }, view_app, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("input", true));
    rt
}

#[test]
fn default_expands_static_text_runs_even_when_system_screen_reader_is_false() {
    let mut rt = make_app_runtime();
    assert!(!rt.system_screen_reader());
    assert!(rt.a11y_expand_static_text_runs());

    // Headless `set_system_screen_reader` must not suppress static `TextRun` expansion directly.
    rt.set_system_screen_reader(true);
    rt.set_system_screen_reader(false);
    assert!(rt.a11y_expand_static_text_runs());

    rt.a11y_activate("Default");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());

    let tree = rt.accessibility_tree();
    let (static_id, static_node) = find_by_key(&tree, "static");
    let (linked_id, _) = find_by_key(&tree, "linked");
    let (input_id, input_node) = find_by_key(&tree, "input");

    assert_eq!(static_node.value(), Some("Hello selectable world"));
    assert!(count_descendant_role(&tree, static_id, Role::TextRun) > 0);
    assert!(count_descendant_role(&tree, linked_id, Role::TextRun) > 0);
    assert_eq!(count_descendant_role(&tree, linked_id, Role::Link), 1);
    assert_eq!(input_node.value(), Some("Draft reply"));
    assert!(count_descendant_role(&tree, input_id, Role::TextRun) > 0);
}

#[test]
fn collapsed_skips_static_text_runs_keeps_focused_input_and_toggles_cleanly() {
    let mut rt = make_app_runtime();
    rt.set_a11y_expand_static_text_runs(false);
    assert!(!rt.a11y_expand_static_text_runs());

    rt.a11y_activate("Collapsed");
    rt.frame(0.0);
    let initial = rt.a11y_update().expect("initial update");
    assert!(rt.a11y_update().is_none(), "steady turn must emit no update");

    let (static_id, static_node) = find_by_key(&initial, "static");
    let (linked_id, linked_node) = find_by_key(&initial, "linked");
    let (input_id, input_node) = find_by_key(&initial, "input");
    let collapsed_bounds = effective_bounds(static_node);
    let collapsed_linked_bounds = effective_bounds(linked_node);

    assert_eq!(static_node.value(), Some("Hello selectable world"));
    assert!(collapsed_bounds[2] > collapsed_bounds[0]);
    assert_eq!(count_descendant_role(&initial, static_id, Role::TextRun), 0);

    assert_eq!(linked_node.value(), Some("Read docs now"));
    assert!(collapsed_linked_bounds[1] >= collapsed_bounds[3]);
    assert_eq!(count_descendant_role(&initial, linked_id, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&initial, linked_id, Role::Link), 1);

    assert_eq!(input_node.value(), Some("Draft reply"));
    assert_eq!(input_node.label(), Some("Prompt"));
    assert!(count_descendant_role(&initial, input_id, Role::TextRun) > 0);
    assert!(input_node.text_selection().is_some());

    // Flip `false -> true` without a new commit: urgent invalidation immediately emits all runs.
    rt.set_a11y_expand_static_text_runs(true);
    assert!(rt.core().a11y_urgent(), "enabling static text runs must mark tree urgent");
    let expanded_upd = rt.a11y_update().expect("expansion must emit incremental update");
    assert!(expanded_upd.nodes.iter().any(|(_, n)| n.role() == Role::TextRun));
    assert!(rt.a11y_update().is_none(), "post-expansion steady turn must be empty");

    let expanded = rt.accessibility_tree();
    let (exp_static_id, exp_static_node) = find_by_key(&expanded, "static");
    let (exp_linked_id, exp_linked_node) = find_by_key(&expanded, "linked");
    let (exp_input_id, _) = find_by_key(&expanded, "input");
    assert_eq!(effective_bounds(exp_static_node), collapsed_bounds);
    assert_eq!(effective_bounds(exp_linked_node), collapsed_linked_bounds);
    assert!(count_descendant_role(&expanded, exp_static_id, Role::TextRun) > 0);
    assert!(count_descendant_role(&expanded, exp_linked_id, Role::TextRun) > 0);
    assert_eq!(count_descendant_role(&expanded, exp_linked_id, Role::Link), 1);
    assert!(count_descendant_role(&expanded, exp_input_id, Role::TextRun) > 0);

    // Flip `true -> false`: static `TextRun`s prune cleanly while links and input runs remain.
    rt.set_a11y_expand_static_text_runs(false);
    assert!(rt.core().a11y_urgent(), "disabling static text runs must mark tree urgent");
    assert!(rt.a11y_update().is_some());
    assert!(rt.a11y_update().is_none());

    let recollapsed = rt.accessibility_tree();
    let (rc_static_id, rc_static_node) = find_by_key(&recollapsed, "static");
    let (rc_linked_id, _) = find_by_key(&recollapsed, "linked");
    let (rc_input_id, _) = find_by_key(&recollapsed, "input");
    assert_eq!(rc_static_node.value(), Some("Hello selectable world"));
    assert_eq!(effective_bounds(rc_static_node), collapsed_bounds);
    assert_eq!(count_descendant_role(&recollapsed, rc_static_id, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&recollapsed, rc_linked_id, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&recollapsed, rc_linked_id, Role::Link), 1);
    assert!(count_descendant_role(&recollapsed, rc_input_id, Role::TextRun) > 0);
}

#[test]
fn caret_browsing_omits_selection_while_static_text_runs_are_collapsed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(400.0, 200.0)
            .child(
                text("Hello caret browsing world")
                    .key("cb")
                    .selectable(true)
                    .caret_browsing(true)
                    .size(300.0, 40.0),
            )
            .child(el().key("other").role("button").label("Other").focusable(true).size(80.0, 30.0))
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("CaretCollapse");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let focused_tree = rt.accessibility_tree();
    let (cb_id, cb_node) = find_by_key(&focused_tree, "cb");
    assert!(cb_node.text_selection().is_some());
    assert!(count_descendant_role(&focused_tree, cb_id, Role::TextRun) > 0);

    rt.set_a11y_expand_static_text_runs(false);
    assert!(rt.a11y_update().is_some());
    let collapsed = rt.accessibility_tree();
    let (cb_id, cb_node) = find_by_key(&collapsed, "cb");
    assert_eq!(count_descendant_role(&collapsed, cb_id, Role::TextRun), 0);
    assert!(cb_node.text_selection().is_none(), "collapsed static text must not emit dangling text_selection");

    rt.set_a11y_expand_static_text_runs(true);
    assert!(rt.a11y_update().is_some());
    let restored = rt.accessibility_tree();
    let (cb_id, cb_node) = find_by_key(&restored, "cb");
    assert!(count_descendant_role(&restored, cb_id, Role::TextRun) > 0);
    assert!(cb_node.text_selection().is_some());
}

#[test]
fn plain_selection_group_publishes_non_empty_selection_and_omits_when_collapsed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").size(400.0, 200.0).child(
            col()
                .key("grp")
                .role("group")
                .selection_group(true)
                .size(400.0, 100.0)
                .child(text("Hello selectable world").key("t").selectable(true).size(300.0, 40.0)),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("PlainGroupSel");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let initial = rt.accessibility_tree();
    assert!(find_by_key(&initial, "grp").1.text_selection().is_none());

    // Drag across the selectable text inside the non-caret_browsing selection_group.
    rt.pointer_down(2.0, 12.0);
    rt.pointer_move(250.0, 12.0);
    rt.pointer_up(250.0, 12.0);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let selected = rt.accessibility_tree();
    let (_, grp_node) = find_by_key(&selected, "grp");
    assert!(grp_node.text_selection().is_some(), "non-empty drag selection should be published");
    assert!(grp_node.is_read_only());

    // Collapsing static text runs must clear text_selection so no dangling TextRun id is emitted.
    rt.set_a11y_expand_static_text_runs(false);
    assert!(rt.a11y_update().is_some());
    let collapsed = rt.accessibility_tree();
    assert!(find_by_key(&collapsed, "grp").1.text_selection().is_none());
}

#[test]
fn text_runs_suppressed_flag_tracks_collapsed_selectable_static_text() {
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("root")
            .size(600.0, 300.0)
            .child(text("Selectable").key("sel").selectable(true).size(200.0, 24.0))
            .child(text("Plain").key("plain").size(200.0, 24.0))
            .child(el().key("btn").role("button").label("Go").size(80.0, 24.0))
            .child(
                text_input(&s.edit, crate::tok::type_::BODY)
                    .key("input")
                    .label("Prompt")
                    .w(200.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
    }

    let mut rt = Runtime::new(
        App { edit: TextEdit::new("Draft") },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("SuppressedFlag");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    let expanded = rt.accessibility_tree();
    for key in ["sel", "plain", "btn", "input"] {
        assert!(!find_by_key(&expanded, key).1.is_text_runs_suppressed(), "{key} default");
    }

    rt.set_a11y_expand_static_text_runs(false);
    assert!(rt.a11y_update().is_some());
    let collapsed = rt.accessibility_tree();
    assert!(find_by_key(&collapsed, "sel").1.is_text_runs_suppressed());
    for key in ["plain", "btn", "input"] {
        assert!(!find_by_key(&collapsed, key).1.is_text_runs_suppressed(), "{key} collapsed");
    }

    rt.set_a11y_expand_static_text_runs(true);
    assert!(rt.a11y_update().is_some());
    let restored = rt.accessibility_tree();
    assert!(!find_by_key(&restored, "sel").1.is_text_runs_suppressed());
}

#[test]
fn author_labelled_buttons_prune_partial_labels_and_document_emits_static_text_runs() {
    struct DocApp {
        as_doc: bool,
    }
    fn view(s: &DocApp, _: &mut Cx<DocApp>) -> El {
        let mut redacted = text("Hidden").key("doc-redacted").size(100.0, 20.0);
        redacted.text.as_mut().unwrap().redacted = true;
        col()
            .key("root")
            .size(600.0, 600.0)
            .child(text("Outside plain").key("outside-plain").size(160.0, 20.0))
            .child(text("Header").key("ref-hdr").size(100.0, 20.0))
            .child(
                col()
                    .key("doc")
                    .role("document")
                    .size(500.0, 400.0)
                    .child(text("Read").key("doc-plain").size(120.0, 20.0))
                    .child(redacted)
                    .child(text("Secret").key("doc-secure").secure().size(120.0, 20.0))
                    .child(
                        row()
                            .key("summary-btn")
                            .role("button")
                            .label("Ran 3 commands · 5 reads")
                            .focusable(true)
                            .size(200.0, 24.0)
                            .child(text("Read").key("summary-part-1").size(40.0, 18.0))
                            .child(text(" files").key("summary-part-2").size(50.0, 18.0))
                            .child(text("Off").key("summary-live-off").live_region(LiveRegion::Off).size(30.0, 18.0))
                            .child(text("Running").key("summary-live").live_region(LiveRegion::Polite).size(50.0, 18.0))
                            .child(
                                text("Inspect")
                                    .key("summary-action")
                                    .a11y_action("inspect", "Inspect", |_: &mut DocApp, _| {})
                                    .size(50.0, 18.0),
                            ),
                    )
                    .child(
                        row()
                            .key("def-btn")
                            .role("button")
                            .default_button()
                            .label("Confirm action")
                            .focusable(true)
                            .size(120.0, 24.0)
                            .child(text("Go").key("def-btn-part").size(30.0, 18.0)),
                    )
                    .child(
                        row()
                            .key("lby-btn")
                            .role("button")
                            .labelled_by("ref-hdr")
                            .focusable(true)
                            .size(120.0, 24.0)
                            .child(text("Chip").key("lby-btn-part").size(40.0, 18.0)),
                    )
                    .child(
                        row()
                            .key("btn-with-link")
                            .role("button")
                            .label("Open docs")
                            .focusable(true)
                            .size(160.0, 24.0)
                            .child(
                                rich("See ref", vec![])
                                    .key("btn-link-text")
                                    .link(Link::new(4..7, "https://example.com"))
                                    .on_link(|_: &mut DocApp, _, _| {})
                                    .size(100.0, 18.0),
                            ),
                    )
                    .child(
                        row()
                            .key("unlabelled-btn")
                            .role("button")
                            .focusable(true)
                            .size(120.0, 24.0)
                            .child(text("Save").key("unlabelled-btn-text").size(50.0, 18.0)),
                    )
                    .child(
                        col()
                            .key("term")
                            .role("terminal")
                            .size(200.0, 24.0)
                            .child(text("ls -la").key("term-text").size(100.0, 18.0)),
                    )
                    .child(
                        row()
                            .key("tab")
                            .role("tab")
                            .label("Tab 1")
                            .focusable(true)
                            .size(100.0, 24.0)
                            .child(text("Extra").key("tab-text").size(50.0, 18.0)),
                    ),
            )
            .child(
                col()
                    .key("toggle")
                    .role(if s.as_doc { "document" } else { "group" })
                    .size(200.0, 40.0)
                    .child(memo("memo-wrap", 1u64, || {
                        row().size(100.0, 20.0).child(text("Grep").key("memo-text").size(100.0, 20.0))
                    })),
            )
    }

    let mut rt = Runtime::new(DocApp { as_doc: false }, view, (600.0, 600.0), Env::new(true, 1.0));
    rt.a11y_activate("DocStatic");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());

    let tree = rt.accessibility_tree();
    let has_key = |t: &TreeUpdate, k: &str| t.nodes.iter().any(|(_, n)| n.author_id() == Some(k));
    assert!(!has_key(&tree, "summary-part-1"));
    assert!(!has_key(&tree, "summary-part-2"));
    assert!(!has_key(&tree, "summary-live-off"));
    assert!(has_key(&tree, "summary-live"));
    assert!(has_key(&tree, "summary-action"));
    assert!(!has_key(&tree, "def-btn-part"));
    assert!(!has_key(&tree, "lby-btn-part"));
    assert!(has_key(&tree, "btn-link-text"));
    assert!(has_key(&tree, "unlabelled-btn-text"));
    assert!(has_key(&tree, "tab-text"));

    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "outside-plain").0, Role::TextRun), 0);
    assert!(count_descendant_role(&tree, find_by_key(&tree, "doc-plain").0, Role::TextRun) > 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "doc-redacted").0, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "doc-secure").0, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "unlabelled-btn").0, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "term").0, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "tab").0, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "memo-text").0, Role::TextRun), 0);

    let memo_text_id = find_by_key(&tree, "memo-text").0;
    let doc_plain_id = find_by_key(&tree, "doc-plain").0;
    assert!(rt.a11y_update().is_none(), "steady turn before toggle must be empty");

    // Toggling an ancestor from group to document emits TextRuns directly in the incremental update.
    rt.update(|s, _| s.as_doc = true);
    rt.frame(0.0);
    let enter_upd = rt.a11y_update().expect("entering document must emit incremental update");
    assert!(enter_upd.tree.is_none(), "entering document must be incremental, not a full rebuild");
    assert!(
        count_descendant_role(&enter_upd, memo_text_id, Role::TextRun) > 0,
        "entering document must emit memo-text TextRuns in incremental update"
    );
    assert!(rt.a11y_update().is_none(), "steady turn after entering document must be empty");

    // Toggling back from document to group prunes TextRuns directly in the incremental update.
    rt.update(|s, _| s.as_doc = false);
    rt.frame(0.0);
    let leave_upd = rt.a11y_update().expect("leaving document must emit incremental update");
    assert!(leave_upd.tree.is_none(), "leaving document must be incremental, not a full rebuild");
    assert!(
        find_by_key(&leave_upd, "memo-text").1.children().is_empty(),
        "leaving document must clear memo-text TextRun children in incremental update"
    );
    assert!(rt.a11y_update().is_none(), "steady turn after leaving document must be empty");

    // Re-enter document and disable static run expansion to verify runs clear in incremental update.
    rt.update(|s, _| s.as_doc = true);
    rt.frame(0.0);
    let reenter_upd = rt.a11y_update().expect("re-entering document emits update");
    assert!(count_descendant_role(&reenter_upd, memo_text_id, Role::TextRun) > 0);
    rt.set_a11y_expand_static_text_runs(false);
    let collapse_upd = rt.a11y_update().expect("disabling static expansion emits update");
    assert!(
        collapse_upd.nodes.iter().any(|(id, n)| *id == doc_plain_id && n.children().is_empty()),
        "disabling static expansion must clear doc-plain children"
    );
    assert!(
        collapse_upd.nodes.iter().any(|(id, n)| *id == memo_text_id && n.children().is_empty()),
        "disabling static expansion must clear memo-text children"
    );
}
