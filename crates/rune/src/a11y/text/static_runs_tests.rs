//! Tests for gating eager `Role::TextRun` expansion on non-editable static selectable text via
//! `Runtime::{a11y_expand_static_text_runs, set_a11y_expand_static_text_runs}` (`#9737`).

use rune_a11y::{A11yTree, Affine, Node as AkNode, NodeId as AkId, Point, Role, TreeUpdate};

use crate::{
    Cx, El, Env, InlineImage, Key, KeyEvent, Link, LiveRegion, Mods, Pixels, Runtime, TextEdit,
    col, el, memo, rich,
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

fn collect_descendant_runs<'a>(
    tree: &'a TreeUpdate,
    id: AkId,
    out: &mut Vec<(AkId, &'a AkNode)>,
) {
    let Some((_, node)) = tree.nodes.iter().find(|(nid, _)| *nid == id) else {
        return;
    };
    for &cid in node.children() {
        if let Some((_, child)) = tree.nodes.iter().find(|(nid, _)| *nid == cid) {
            if child.role() == Role::TextRun {
                out.push((cid, child));
            }
            collect_descendant_runs(tree, cid, out);
        }
    }
}

fn assert_runs_valid(tree: &TreeUpdate, key: &str, expected: &str) -> usize {
    let (id, _) = find_by_key(tree, key);
    let mut runs = Vec::new();
    collect_descendant_runs(tree, id, &mut runs);
    assert!(!runs.is_empty(), "expected TextRun children for {key:?}");
    let mut joined = String::with_capacity(expected.len());
    for (idx, &(_, run)) in runs.iter().enumerate() {
        let val = run.value().expect("TextRun value");
        joined.push_str(val);
        let lengths = run.character_lengths();
        let positions = run.character_positions().expect("character_positions");
        let widths = run.character_widths().expect("character_widths");
        let word_starts = run.word_starts();
        assert!(lengths.len() <= 255, "{key} run {idx} exceeded 255 chars");
        assert_eq!(positions.len(), lengths.len(), "{key} run {idx} positions len");
        assert_eq!(widths.len(), lengths.len(), "{key} run {idx} widths len");
        assert!(positions.iter().all(|p| p.is_finite()), "{key} run {idx} finite positions");
        assert!(
            widths.iter().all(|w| w.is_finite() && *w >= 0.0),
            "{key} run {idx} finite non-neg widths"
        );
        let mut acc = 0usize;
        for &len in lengths {
            acc += usize::from(len);
            assert!(val.is_char_boundary(acc), "{key} run {idx} char boundary {acc}");
        }
        assert_eq!(acc, val.len(), "{key} run {idx} lengths sum");
        assert!(word_starts.windows(2).all(|w| w[0] < w[1]), "{key} run {idx} sorted word_starts");
        assert!(word_starts.iter().all(|&w| usize::from(w) < lengths.len()), "{key} run {idx} ws oob");
        if idx == 0 {
            assert!(!word_starts.contains(&0), "{key} run 0 must not contain word_start 0");
        }
        if let Some(prev) = run.previous_on_line() {
            assert!(idx > 0 && prev == runs[idx - 1].0, "{key} run {idx} previous_on_line");
            assert_eq!(runs[idx - 1].1.next_on_line(), Some(runs[idx].0));
        }
        if let Some(next) = run.next_on_line() {
            assert!(idx + 1 < runs.len() && next == runs[idx + 1].0, "{key} run {idx} next_on_line");
            assert_eq!(runs[idx + 1].1.previous_on_line(), Some(runs[idx].0));
        }
    }
    assert_eq!(joined, expected, "{key} concatenated TextRuns mismatch");
    runs.len()
}

fn slot_is_elided<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).expect("tree slot");
    rt.tree.node(slot).elided.is_some()
}

#[test]
fn elided_static_text_and_heading_emit_full_runs_in_root_web_area() {
    const LBL: &str = "Nightly release automation pipeline description that visually truncates";
    const HDR: &str = "Scheduled Automations Dashboard Heading That Overflows";
    const RICH: &str = "Rich styled automation summary label that definitely truncates";
    const CLAMPED: &str = "First wrapped line of a clamped summary block\nSecond line with extra words that overflow two lines quickly";
    const SEL: &str = "Selectable truncated status message inside root web area";

    struct State {
        width: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let w = s.width;
        col()
            .key("web")
            .role("root_web_area")
            .size(w, 400.0)
            .child(text(LBL).key("lbl").truncate().size(w, 20.0))
            .child(text(HDR).key("hdr").role("heading").level(2).truncate().size(w, 24.0))
            .child(rich(RICH, vec![]).key("rich-lbl").truncate().size(w, 20.0))
            .child(text(CLAMPED).key("clamped").wrap().max_lines(2).size(w, 80.0))
            .child(text(SEL).key("sel-trunc").selectable(true).truncate().size(w, 20.0))
            .child(
                row()
                    .key("auto-row")
                    .role("button")
                    .label("Automation row summary")
                    .focusable(true)
                    .size(w, 24.0)
                    .child(text("Very long truncated child label").key("btn-child").truncate().size(w, 18.0))
                    .child(
                        text("Very long hidden truncated child")
                            .key("btn-hidden")
                            .a11y_hidden()
                            .truncate()
                            .size(w, 18.0),
                    ),
            )
            .child(
                row()
                    .key("raw-btn")
                    .role("button")
                    .focusable(true)
                    .size(w, 24.0)
                    .child(
                        text("Very long unlabelled button caption")
                            .key("raw-btn-child")
                            .truncate()
                            .size(w, 18.0),
                    ),
            )
            .child(
                text("Very long hidden standalone truncated label")
                    .key("hidden")
                    .a11y_hidden()
                    .truncate()
                    .size(w, 20.0),
            )
    }

    let mut rt = Runtime::new(State { width: 60.0 }, view, (1200.0, 400.0), Env::new(true, 1.0));
    rt.a11y_activate("ElidedStatic");
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert!(rt.a11y_update().is_none(), "steady turn must be empty");

    for key in ["lbl", "hdr", "rich-lbl", "clamped", "sel-trunc"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided at 60pt");
    }

    let tree = rt.accessibility_tree();
    assert_eq!(find_by_key(&tree, "lbl").1.value(), Some(LBL));
    assert_eq!(find_by_key(&tree, "hdr").1.role(), Role::Heading);
    assert_eq!(find_by_key(&tree, "hdr").1.label(), Some(HDR));
    assert_runs_valid(&tree, "lbl", LBL);
    assert_runs_valid(&tree, "hdr", HDR);
    assert_runs_valid(&tree, "rich-lbl", RICH);
    assert_runs_valid(&tree, "clamped", CLAMPED);
    assert_runs_valid(&tree, "sel-trunc", SEL);

    let has_key = |k: &str| tree.nodes.iter().any(|(_, n)| n.author_id() == Some(k));
    assert!(!has_key("btn-child"), "author-labelled button still prunes truncated label child");
    assert!(!has_key("btn-hidden"), "a11y_hidden truncated child stays hidden");
    assert!(!has_key("hidden"), "a11y_hidden truncated text stays hidden");
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "raw-btn").0, Role::TextRun), 0);

    // Full unelided text appears in RootWebArea DocumentRange and word/box/point queries stay safe.
    let resolved = A11yTree::new(tree.clone(), true);
    let (web_id, _) = find_by_key(&tree, "web");
    let web = resolved.node_by_id(web_id).expect("RootWebArea node");
    let doc_range = web.document_range();
    let doc_text = doc_range.text();
    for expected in [LBL, HDR, RICH, CLAMPED, SEL] {
        assert!(doc_text.contains(expected), "DocumentRange missing {expected:?}");
    }
    assert!(!doc_text.contains('…'), "DocumentRange must not contain ellipsis: {doc_text:?}");
    let boxes = doc_range.bounding_boxes();
    assert!(!boxes.is_empty());
    for b in boxes {
        assert!(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite());
        assert!(b.width() >= 0.0 && b.height() >= 0.0);
    }
    let mut pos = web.document_start();
    let mut steps = 0usize;
    while !pos.is_document_end() {
        let next = pos.forward_to_word_end();
        assert!(next != pos, "forward_to_word_end must make progress");
        pos = next;
        steps += 1;
        assert!(steps < 500, "word stepping must terminate");
    }
    let _ = web.text_position_at_point(Point::new(10.0, 10.0));
    let _ = web.text_position_at_point(Point::new(f64::NAN, 0.0));

    // Widen to unelide, then narrow to re-elide; steady turns remain empty.
    rt.update(|s, _| s.width = 1200.0);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert!(!slot_is_elided(&rt, "lbl"));
    assert_runs_valid(&rt.accessibility_tree(), "lbl", LBL);
    assert!(rt.a11y_update().is_none());

    rt.update(|s, _| s.width = 60.0);
    rt.frame(0.0);
    assert!(rt.a11y_update().is_some());
    assert!(slot_is_elided(&rt, "lbl"));
    assert_runs_valid(&rt.accessibility_tree(), "lbl", LBL);
    assert!(rt.a11y_update().is_none());
}

#[test]
fn elided_static_text_handles_utf8_rewrites_pills_and_run_max_bytes() {
    const UTF8: &str = "Привет мир 日本語テスト 🚀🎉 café résumé — trailing overflow text";
    const REWRITE: &str = "Run [raw] ~pad~ automation quickly now";
    const PILL: &str = "Launch $x$ every single morning for team";
    let chunked = format!("{} middle {} tail words", "w".repeat(260), "z".repeat(270));
    let exact_max = "a".repeat(super::RUN_MAX_BYTES);
    let over_max = "b".repeat(super::RUN_MAX_BYTES + 1);

    struct State {
        chunked: String,
        exact_max: String,
        over_max: String,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("web")
            .role("root_web_area")
            .size(60.0, 300.0)
            .child(text(UTF8).key("utf8").truncate().size(60.0, 20.0))
            .child(
                text(REWRITE)
                    .key("rewrite")
                    .a11y_replace(4..9, "safe")
                    .uncopied(10..15)
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(
                text(PILL)
                    .key("pill")
                    .inline_image(7..10, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("rocket"))
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(text(s.chunked.as_str()).key("chunked").truncate().size(60.0, 20.0))
            .child(text(s.exact_max.as_str()).key("exact-max").truncate().size(60.0, 20.0))
            .child(text(s.over_max.as_str()).key("over-max").truncate().size(60.0, 20.0))
    }

    let mut rt = Runtime::new(
        State { chunked: chunked.clone(), exact_max: exact_max.clone(), over_max: over_max.clone() },
        view,
        (200.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ElidedEdge");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    for key in ["utf8", "rewrite", "pill", "chunked", "exact-max", "over-max"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided");
    }

    let tree = rt.accessibility_tree();
    assert_runs_valid(&tree, "utf8", UTF8);
    assert_runs_valid(&tree, "rewrite", "Run safe  automation quickly now");
    assert_runs_valid(&tree, "pill", "Launch rocket every single morning for team");
    assert!(assert_runs_valid(&tree, "chunked", &chunked) >= 3);
    assert_eq!(assert_runs_valid(&tree, "exact-max", &exact_max), super::RUN_MAX_BYTES.div_ceil(255));
    let (over_id, over_node) = find_by_key(&tree, "over-max");
    assert_eq!(count_descendant_role(&tree, over_id, Role::TextRun), 0);
    assert_eq!(over_node.value(), Some(over_max.as_str()));

    // Verify `node_lines` (content-space, local=false) and byte_at/position round-trip on UTF-8.
    let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("utf8")).expect("utf8 slot");
    let (content, lines) = rt.core().a11y_lines(slot).expect("a11y_lines");
    assert_eq!(content.as_ref(), UTF8);
    for (k, l) in lines.iter().enumerate() {
        for c in 0..l.lengths.len() {
            let b = super::runs::byte_at(&lines, k, c).expect("byte_at");
            assert!(content.is_char_boundary(b));
            assert_eq!(super::runs::position(&lines, b), Some((k, c)));
        }
    }
    let last = lines.len() - 1;
    assert_eq!(super::runs::byte_at(&lines, last, lines[last].lengths.len()), Some(UTF8.len()));
}

#[test]
fn elided_static_text_leaves_inputs_empty_and_secure_unchanged() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut field = text_input(&s.edit, crate::tok::type_::BODY)
            .key("input")
            .label("Prompt")
            .size(60.0, 28.0)
            .on_edit(|s: &mut State| &mut s.edit);
        if let Some(t) = &mut field.text {
            t.wrap = false;
            t.truncate = true;
        }
        let mut redacted = text("Very long redacted text that must never emit runs")
            .key("redacted")
            .truncate()
            .size(60.0, 20.0);
        if let Some(t) = &mut redacted.text {
            t.redacted = true;
        }
        col()
            .key("web")
            .role("root_web_area")
            .size(60.0, 240.0)
            .child(field)
            .child(text("").key("empty-plain").size(60.0, 20.0))
            .child(text("").key("empty").truncate().size(60.0, 20.0))
            .child(
                text("Very long secret token that must never leak into runs")
                    .key("secure")
                    .secure()
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(redacted)
            .child(
                col().secure().size(60.0, 20.0).child(
                    text("Very long inherited secret token that must stay hidden")
                        .key("nested-secure")
                        .truncate()
                        .size(60.0, 20.0),
                ),
            )
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("Very long editable input text that overflows 60pt easily") },
        view,
        (200.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ElidedGuards");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let input_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("input")).unwrap();
    assert!(rt.tree.node(input_slot).elided.is_some());
    assert!(rt.core().a11y_uses_long_field(input_slot));
    assert!(rt.core().a11y_lines(input_slot).is_none());

    let tree = rt.accessibility_tree();
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "input").0, Role::TextRun), 0);
    assert!(!slot_is_elided(&rt, "empty"));
    let empty_id = find_by_key(&tree, "empty").0;
    let empty_plain_id = find_by_key(&tree, "empty-plain").0;
    assert_eq!(
        count_descendant_role(&tree, empty_id, Role::TextRun),
        count_descendant_role(&tree, empty_plain_id, Role::TextRun),
        "empty truncated text must match non-truncated empty text"
    );
    assert_runs_valid(&tree, "empty", "");
    let empty_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("empty")).unwrap();
    rt.core_mut().tree.node_mut(empty_slot).set_elided(Some(crate::runtime::Elision::new(0, 0, 0)));
    assert!(rt.core().a11y_lines(empty_slot).is_none(), "elided empty text must return None");
    let (sec_id, sec_node) = find_by_key(&tree, "secure");
    assert_eq!(sec_node.value(), None);
    assert_eq!(count_descendant_role(&tree, sec_id, Role::TextRun), 0);
    assert_eq!(count_descendant_role(&tree, find_by_key(&tree, "redacted").0, Role::TextRun), 0);

    for key in ["secure", "redacted", "nested-secure"] {
        let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
        assert!(rt.core().a11y_lines(slot).is_none(), "{key} must not produce a11y_lines");
    }
}
