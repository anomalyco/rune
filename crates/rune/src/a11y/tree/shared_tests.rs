//! Behavior tests preserved from the retired `sent_tests.rs` suite plus P1 revision-ordering
//! checks for [`super::A11yTree`]'s single canonical `SharedA11yTree`.

#[allow(unused_imports)]
use crate::a11y::a11y_ext::*;
use rune_a11y::{
    A11yTree as CanonicalTree, Action, ActionRequest, BridgeChangeHandler, Role, SharedA11yTree,
    TreeId,
};

use super::super::AccessibilityLink;
use super::{element_id, last_scroll_built_key_index, split_id};
use crate::{Cx, El, Env, Runtime, ScrollSpec, col, row, text};

#[test]
fn sticky_header_with_keyed_relations_scrolls_without_building_key_index() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut scroller = col()
            .key("scroller")
            .scroll(ScrollSpec::default())
            .size(240.0, 120.0)
            .child(
                row()
                    .key("sticky-hdr")
                    .role("listbox")
                    .focusable(true)
                    .labelled_by("ext-title")
                    .described_by("ext-desc")
                    .controls("ext-panel")
                    .owns("ext-owned")
                    .active_descendant("opt-1")
                    .sticky_top(0.0)
                    .size(220.0, 24.0)
                    .child(
                        row()
                            .key("opt-1")
                            .role("option")
                            .label("Option 1")
                            .size(80.0, 18.0),
                    ),
            )
            .child(
                text("Sticky selectable line")
                    .key("sticky-txt")
                    .selectable(true)
                    .sticky_top(24.0)
                    .size(220.0, 20.0),
            );
        for i in 0..20 {
            scroller = scroller.child(
                text(format!("Row {i}: {}", "payload ".repeat(24)))
                    .key(format!("row-{i}"))
                    .selectable(true)
                    .size(220.0, 24.0),
            );
        }
        col()
            .key("root")
            .size(300.0, 260.0)
            .child(text("Board Title").key("ext-title").size(160.0, 18.0))
            .child(text("Board Description").key("ext-desc").size(160.0, 18.0))
            .child(
                col()
                    .key("ext-panel")
                    .role("region")
                    .label("Panel")
                    .size(100.0, 20.0),
            )
            .child(
                col()
                    .key("ext-owned")
                    .role("region")
                    .label("Owned")
                    .size(100.0, 20.0),
            )
            .child(scroller)
    }

    let mut rt = Runtime::new((), view, (300.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Window").expect("initial update");
    assert!(initial.nodes.len() > 20);

    // Scroll down on the `scrolled_only` fast path; `check_sent` inside `update_with_revision`
    // verifies full-walk parity and precomputed relations avoid building `KeyIndex`.
    rt.update_if(|_, tx| {
        tx.scroll_to_instant("scroller", 0.0, 90.0);
        false
    });
    rt.frame(0.0);
    let scrolled = link.service(&mut rt, "Window").expect("scrolled update");
    assert!(
        !last_scroll_built_key_index(rt.core().semantic_view()),
        "scrolled_only sticky rebuild must not construct KeyIndex"
    );
    let (_, hdr) = scrolled
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some("sticky-hdr"))
        .expect("sticky header bounds update emitted on scroll");
    assert_eq!(hdr.label(), Some("Board Title"));
    assert_eq!(hdr.description(), Some("Board Description"));
    assert_eq!(hdr.controls().len(), 1);
    assert_eq!(hdr.owns().len(), 1);
    assert!(hdr.active_descendant().is_some());
}

#[test]
fn sub_node_pruning_and_text_sub_print_reuse_preserve_full_build_parity() {
    struct S {
        body: String,
        label: &'static str,
        show_extra: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().key("root").size(300.0, 260.0).child(
            text(s.body.clone())
                .key("doc")
                .selectable(true)
                .label(s.label)
                .link(crate::Link::new(0..4, "top"))
                .size(280.0, 80.0),
        );
        if s.show_extra {
            root = root.child(
                text("Extra sibling")
                    .key("extra")
                    .selectable(true)
                    .size(200.0, 20.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        S {
            body: "Line one\nLine two\nLine three\nLine four".to_owned(),
            label: "v1",
            show_extra: true,
        },
        view,
        (300.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    // 1. Non-text attribute change on selectable text: text_sub_print matches, so
    // walk::build_with_reuse skips emitting TextRun/Link sub-nodes while check_sent passes.
    rt.update(|s, _| s.label = "v2");
    rt.frame(0.0);
    let attr_upd = link.service(&mut rt, "Window").expect("label update");
    let doc_nid = rt
        .core()
        .semantic_view()
        .iter_slot_nodes()
        .find_map(|(_, n)| (n.key.as_deref() == Some("doc")).then_some(n.id))
        .expect("doc");
    assert!(
        attr_upd
            .nodes
            .iter()
            .any(|(id, _)| *id == element_id(doc_nid)),
        "parent element node updates on label change"
    );
    assert!(
        !attr_upd
            .nodes
            .iter()
            .any(|(id, _)| split_id(*id).0 == doc_nid && split_id(*id).1 != 0),
        "unchanged TextRun/Link sub-nodes must be reused without re-emission"
    );

    // 2. Shrink line count without unmounting any top-level slot: direct sub_stack pruning
    // removes obsolete TextRun sub-nodes while check_sent verifies full parity.
    rt.update(|s, _| s.body = "Line one".to_owned());
    rt.frame(0.0);
    let _ = link.service(&mut rt, "Window").expect("shrink lines update");

    // 3. Unmount a top-level sibling: exercises O(unmounted) pruning + sub_prints cleanup.
    rt.update(|s, _| s.show_extra = false);
    rt.frame(0.0);
    let _ = link
        .service(&mut rt, "Window")
        .expect("unmount sibling update");
}

#[test]
fn line_cache_invalidates_on_in_place_resize_rebreak() {
    struct S {
        w: crate::Live<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(360.0, 200.0).child(
            col().key("box").w(320.0).h(160.0).live_width(&s.w).child(
                text("alpha beta gamma delta epsilon zeta eta theta")
                    .key("wrapped")
                    .wrap()
                    .selectable(true)
                    .w_full(),
            ),
        )
    }

    let w = crate::Live::new(320.0f32);
    let mut rt = Runtime::new(
        S { w: w.clone() },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    let wrapped_info = |rt: &Runtime<S>| {
        let view = rt.core().semantic_view();
        let n = view
            .iter_slot_nodes()
            .find_map(|(_, n)| (n.key.as_deref() == Some("wrapped")).then_some(n))
            .expect("wrapped node");
        let tree = view.a11y().expect("active tree");
        let shared = tree.shared.read();
        let entry = shared.entry(element_id(n.id)).expect("wrapped entry");
        let run_count = entry
            .node
            .children()
            .iter()
            .filter(|&&c| split_id(c).1 != 0)
            .count();
        (n.text_epoch(), run_count)
    };

    let (epoch_before, runs_wide) = wrapped_info(&rt);
    let commits_before = rt.core().semantic_view().commits();
    assert!(runs_wide >= 1);

    // Narrow via live_width: rebreaks wrapped layout in place without a commit or text_epoch bump.
    w.set(70.0);
    rt.frame(0.0);
    assert_eq!(rt.core().semantic_view().commits(), commits_before);
    let _ = link
        .service(&mut rt, "Window")
        .expect("resize rebreak update");
    let (epoch_after, runs_narrow) = wrapped_info(&rt);
    assert_eq!(
        epoch_after, epoch_before,
        "in-place live_width resize keeps text_epoch unchanged"
    );
    assert!(
        runs_narrow > runs_wide,
        "narrower wrap width must invalidate LineCache and produce more TextRun lines: {runs_wide} -> {runs_narrow}"
    );
}

#[test]
fn caret_browsing_blur_clears_selection_even_when_text_sub_print_matches() {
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
            .child(
                crate::el()
                    .key("other")
                    .role("button")
                    .label("Other")
                    .focusable(true)
                    .size(80.0, 30.0),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("CaretBlur");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial update");

    let cb_id = {
        let view = rt.core().semantic_view();
        let n = view
            .iter_slot_nodes()
            .find_map(|(_, n)| (n.key.as_deref() == Some("cb")).then_some(n))
            .expect("cb");
        element_id(n.id)
    };

    let tab = crate::KeyEvent {
        key: crate::Key::Tab,
        mods: crate::Mods::default(),
    };
    // Focus caret-browsing text -> publishes collapsed caret selection.
    rt.key(tab.clone());
    rt.frame(0.0);
    let focus_upd = rt.a11y_update().expect("focus update");
    let focused_cb = focus_upd
        .nodes
        .iter()
        .find(|(id, _)| *id == cb_id)
        .map(|(_, n)| n)
        .expect("cb updated on focus");
    assert!(
        focused_cb.text_selection().is_some(),
        "focused caret-browsing node must publish text_selection"
    );

    // Tab to sibling button -> blurs cb while its text/lines/geometry stay unchanged
    // (text_sub_print matches); blur must clear text_selection rather than restoring stale selection.
    rt.key(tab);
    rt.frame(0.0);
    let blur_upd = rt.a11y_update().expect("blur update");
    let blurred_cb = blur_upd
        .nodes
        .iter()
        .find(|(id, _)| *id == cb_id)
        .map(|(_, n)| n)
        .expect("cb updated on blur");
    assert!(
        blurred_cb.text_selection().is_none(),
        "blurred caret-browsing node must clear text_selection even when sub-nodes are reused"
    );
    assert!(
        rt.core()
            .semantic_view()
            .a11y()
            .expect("active tree")
            .shared
            .read()
            .entry(cb_id)
            .expect("cb entry")
            .node
            .text_selection()
            .is_none(),
        "canonical SharedA11yTree must also clear text_selection on blur"
    );
}

#[test]
fn ancestor_read_only_toggle_invalidates_spelling_error_runs() {
    let _guard = crate::spell::with_test_misspelled(|s| {
        s.find("wrnog").map(|p| vec![(p, p + 5)]).unwrap_or_default()
    });

    struct S {
        ro: bool,
        edit: crate::edit::TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("outer").read_only(s.ro).size(400.0, 120.0).child(
            crate::text_input(&s.edit, crate::tok::type_::BODY)
                .key("field")
                .w(360.0)
                .h(60.0)
                .spellcheck(true)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        S {
            ro: false,
            edit: crate::edit::TextEdit::new("hello wrnog world"),
        },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ReadOnlySpell");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("initial update");

    let has_spelling_run = |rt: &Runtime<S>| {
        let tree = rt.accessibility_tree();
        tree.nodes
            .iter()
            .any(|(_, n)| n.role() == Role::TextRun && n.is_spelling_error())
    };
    assert!(
        has_spelling_run(&rt),
        "writable spellchecked input must emit a spelling-error TextRun"
    );

    // Toggle ancestor read_only to true: text_sub_print must invalidate and clear spelling runs.
    rt.update(|s, _| s.ro = true);
    rt.frame(0.0);
    let ro_upd = rt.a11y_update().expect("ancestor read_only update");
    assert!(
        ro_upd.nodes.iter().any(|(_, n)| n.role() == Role::TextRun),
        "ancestor read_only toggle must rebuild TextRun sub-nodes rather than reusing stale spelling runs"
    );
    assert!(
        !has_spelling_run(&rt),
        "ancestor read_only must suppress spelling-error TextRun markers"
    );

    // Toggle ancestor read_only back to false: spelling-error TextRun returns.
    rt.update(|s, _| s.ro = false);
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("ancestor writable update");
    assert!(
        has_spelling_run(&rt),
        "clearing ancestor read_only must restore spelling-error TextRun markers"
    );
}

#[test]
fn sync_in_place_publishes_revision_before_os_notifications() {
    use std::sync::Arc;

    #[derive(Default)]
    struct S {
        clicks: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 100.0).child(
            crate::el()
                .key("go")
                .role("button")
                .label("Go")
                .size(80.0, 32.0)
                .on_press(|s: &mut S, _: &mut crate::Tx| s.clicks += 1),
        )
    }

    struct ReentrantNotifyTarget {
        shared_inbox: Arc<super::super::Shared>,
        target_id: rune_a11y::NodeId,
        observed_rev: super::super::SemanticRevision,
    }
    impl super::TreeCommitTarget for ReentrantNotifyTarget {
        fn commit_full(
            &mut self,
            shared: &mut SharedA11yTree,
            apply_reset: &mut dyn FnMut(&mut CanonicalTree),
            _apply_diff: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
        ) {
            apply_reset(&mut shared.write());
            // Simulate a synchronous OS notification re-entering Inbox::push_action on initial
            // activation: published_revision must already equal the reset revision.
            self.shared_inbox.enqueue(|inbox| {
                self.observed_rev = inbox.published_revision_for_test();
                inbox.push_action_for_test(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: self.target_id,
                    data: None,
                });
            });
        }
        fn commit_delta(
            &mut self,
            shared: &mut SharedA11yTree,
            apply: &mut dyn FnMut(&mut CanonicalTree, &mut dyn BridgeChangeHandler),
        ) {
            apply(&mut shared.write(), &mut rune_a11y::NoopChangeHandler);
        }
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let btn_id = element_id(
        rt.core()
            .semantic_view()
            .iter_slot_nodes()
            .find_map(|(_, n)| (n.key.as_deref() == Some("go")).then_some(n.id))
            .expect("go button"),
    );

    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(!link.receive_core(rt.core_mut(), "Window"));

    let mut target = ReentrantNotifyTarget {
        shared_inbox: Arc::clone(&link.shared),
        target_id: btn_id,
        observed_rev: super::super::SemanticRevision::NONE,
    };
    assert!(link.sync_in_place(rt.core_mut(), &mut target));
    assert_ne!(
        target.observed_rev,
        super::super::SemanticRevision::NONE,
        "published_revision must be recorded before commit_full raises OS notifications"
    );
    // Draining the re-entrant action queued during commit_full must succeed (not fail BeforeReset).
    assert!(
        link.receive_core(rt.core_mut(), "Window"),
        "re-entrant action queued during initial commit_full must pass revision fence"
    );
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, 1);
}

#[test]
fn rigid_text_translation_reuses_text_runs_and_anchored_container_establishes_transform() {
    use rune_a11y::{NodeId as AkId, Rect};
    use crate::{Align, Side, TextEdit, el, text_input, tok};

    struct S {
        spacer_h: f32,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(500.0, 400.0)
            .child(el().key("spacer").size(20.0, s.spacer_h))
            .child(
                text("Line alpha\nLine beta\nLine gamma")
                    .key("sel")
                    .selectable(true)
                    .size(300.0, 60.0),
            )
            .child(
                text_input(&s.edit, tok::type_::BODY)
                    .key("inp")
                    .label("Note")
                    .size(300.0, 40.0)
                    .on_edit(|s: &mut S| &mut s.edit),
            )
            .child(
                col()
                    .key("pop")
                    .role("menu")
                    .label("Menu")
                    .size(160.0, 80.0)
                    .anchored("spacer", Side::Bottom, Align::Start, 0.0)
                    .child(text("Menu item").key("pop-item").size(140.0, 20.0)),
            )
    }

    let mut rt = Runtime::new(
        S { spacer_h: 20.0, edit: TextEdit::new("hello") },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let _ = link.service(&mut rt, "Window").expect("initial update");

    let ak_id_of = |rt: &Runtime<S>, key: &str| {
        let view = rt.core().semantic_view();
        element_id(
            view.iter_slot_nodes()
                .find_map(|(_, n)| (n.key.as_deref() == Some(key)).then_some(n.id))
                .unwrap(),
        )
    };
    let run_boxes = |rt: &Runtime<S>, owner: AkId| -> Vec<(AkId, Rect)> {
        let view = rt.core().semantic_view();
        let shared = view.a11y().unwrap().shared.read();
        let node = shared.node_by_id(owner).unwrap();
        node.data()
            .children()
            .iter()
            .filter_map(|&c| {
                let cr = shared.node_by_id(c)?;
                (cr.role() == Role::TextRun).then(|| (c, cr.bounding_box().unwrap()))
            })
            .collect()
    };

    let (sel_id, inp_id, pop_id, pop_item_id) = (
        ak_id_of(&rt, "sel"),
        ak_id_of(&rt, "inp"),
        ak_id_of(&rt, "pop"),
        ak_id_of(&rt, "pop-item"),
    );
    let (sel_runs_0, inp_runs_0) = (run_boxes(&rt, sel_id), run_boxes(&rt, inp_id));
    assert!(sel_runs_0.len() >= 3 && !inp_runs_0.is_empty());
    let pop_item_y0 = {
        let view = rt.core().semantic_view();
        let shared = view.a11y().unwrap().shared.read();
        let sel = shared.entry(sel_id).unwrap();
        assert!(sel.node.transform().is_some(), "offset text owner must carry transform");
        assert_eq!(sel.node.bounds().unwrap().y0, 0.0, "text owner bounds stay local");
        assert!(shared.entry(pop_id).unwrap().node.transform().is_some(), "anchored container must carry transform");
        shared.node_by_id(pop_item_id).unwrap().bounding_box().unwrap().y0
    };

    // Rigid +80 pt translation: parent transforms update while TextRuns and pop-item stay untouched.
    rt.update(|s, tx| {
        s.spacer_h = 100.0;
        tx.instant();
    });
    rt.frame(0.0);
    let upd = link.service(&mut rt, "Window").expect("translation update");
    assert!(upd.nodes.iter().any(|(id, _)| *id == sel_id));
    assert!(upd.nodes.iter().any(|(id, _)| *id == inp_id));
    assert!(!upd.nodes.iter().any(|(_, n)| n.role() == Role::TextRun), "rigid move must emit 0 TextRuns");
    assert!(upd.nodes.iter().any(|(id, _)| *id == pop_id));
    assert!(!upd.nodes.iter().any(|(id, _)| *id == pop_item_id), "anchored child must stay local");

    for (before, after) in [
        (&sel_runs_0, &run_boxes(&rt, sel_id)),
        (&inp_runs_0, &run_boxes(&rt, inp_id)),
    ] {
        assert_eq!(before.len(), after.len());
        for ((id0, b0), (id1, b1)) in before.iter().zip(after.iter()) {
            assert_eq!(id0, id1);
            assert!((b1.x0 - b0.x0).abs() < 1e-4 && (b1.x1 - b0.x1).abs() < 1e-4);
            assert!((b1.y0 - (b0.y0 + 80.0)).abs() < 1e-4 && (b1.y1 - (b0.y1 + 80.0)).abs() < 1e-4);
        }
    }
    let pop_item_y1 = rt.core().semantic_view().a11y().unwrap().shared.read()
        .node_by_id(pop_item_id).unwrap().bounding_box().unwrap().y0;
    assert!((pop_item_y1 - (pop_item_y0 + 80.0)).abs() < 1e-4);

    // Content edit still invalidates text_sub_print and re-emits TextRun.
    rt.update(|s, _| s.edit.insert("!"));
    rt.frame(0.0);
    let edit_upd = link.service(&mut rt, "Window").expect("edit update");
    assert!(edit_upd.nodes.iter().any(|(id, n)| split_id(*id).0 == split_id(inp_id).0 && n.role() == Role::TextRun));
}
