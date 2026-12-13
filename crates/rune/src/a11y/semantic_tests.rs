//! Unit tests for monotonic `SemanticRevision` generation tracking, runtime-side generation
//! action fencing (`SemanticActionFence::Generation` at intake and frame drain), regression tests
//! ensuring incremental node updates never drop valid adapter actions (relabeled control, double
//! `ReplaceSelectedText`, double scroll), zero-allocation idle and focus-only paths, wide `f64`
//! bounds past `2^24` pt, secure-subtree suppression, modal isolation, and `El::portal` invariants.

use std::collections::{HashMap, HashSet};

use accesskit::{
    Action as Ak, ActionData, ActionRequest, Node as AkNode, NodeId as AkId, ScrollUnit, TreeId,
    TreeUpdate,
};

use super::AccessibilityLink;
use super::semantic::{SemanticActionFence, SemanticActionRejection, SemanticRevision};
use super::tree::{CHECK_SENT, ROOT};
use crate::edit::TextEdit;
use crate::{
    Color, Cx, El, Env, GrowthSpec, LiveRegion, OverlayTarget, Runtime, ScrollSpec, Transition,
    WheelEvent, col, el, row, text, text_input,
};

#[derive(Default)]
struct TreeMirror {
    root: Option<AkId>,
    focus: Option<AkId>,
    nodes: HashMap<u64, AkNode>,
}

impl TreeMirror {
    fn apply(&mut self, update: &TreeUpdate) {
        if let Some(tree) = &update.tree {
            self.nodes.clear();
            self.root = Some(tree.root);
        }
        self.focus = Some(update.focus);
        for (id, node) in &update.nodes {
            self.nodes.insert(id.0, node.clone());
        }
        if let Some(root) = self.root {
            let mut reachable = HashSet::new();
            let mut stack = vec![root.0];
            while let Some(id) = stack.pop() {
                if reachable.insert(id)
                    && let Some(node) = self.nodes.get(&id)
                {
                    stack.extend(node.children().iter().map(|c| c.0));
                }
            }
            self.nodes.retain(|id, _| reachable.contains(id));
        }
    }

    fn by_key(&self, key: &str) -> Option<(AkId, &AkNode)> {
        self.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(&id, n)| (AkId(id), n))
    }

    fn assert_matches_snapshot(&self, snapshot: &TreeUpdate, phase: &str) {
        assert_eq!(self.focus, Some(snapshot.focus), "{phase}: focus mismatch");
        assert_eq!(
            self.nodes.len(),
            snapshot.nodes.len(),
            "{phase}: node count mismatch (mirror={}, snapshot={})",
            self.nodes.len(),
            snapshot.nodes.len(),
        );
        for (id, expected) in &snapshot.nodes {
            assert_eq!(
                self.nodes.get(&id.0),
                Some(expected),
                "{phase}: node {id:?} ({:?}) diverged from full snapshot",
                expected.author_id(),
            );
        }
    }

    fn assert_single_parent(&self) {
        let mut seen = HashSet::new();
        for (&parent, node) in &self.nodes {
            for child in node.children() {
                assert!(
                    seen.insert(child.0),
                    "node {child:?} has multiple physical parents (seen again under {parent})",
                );
            }
        }
    }
}

struct CheckSentGuard(bool);
impl CheckSentGuard {
    fn disable() -> Self {
        let prev = CHECK_SENT.get();
        CHECK_SENT.set(false);
        Self(prev)
    }
}
impl Drop for CheckSentGuard {
    fn drop(&mut self) {
        CHECK_SENT.set(self.0);
    }
}

fn focus_no_commit<S: 'static>(rt: &mut Runtime<S>, key: &str, keyboard: bool) {
    let path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .path
        .clone();
    let (core, mut app) = rt.split_mut();
    core.set_focus(&mut app, Some(path.to_string()), keyboard);
}

fn click_req(target_node: AkId) -> ActionRequest {
    ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    }
}

fn replace_req(target_node: AkId, value: &str) -> ActionRequest {
    ActionRequest {
        action: Ak::ReplaceSelectedText,
        target_tree: TreeId::ROOT,
        target_node,
        data: Some(ActionData::Value(value.into())),
    }
}

fn scroll_down_item_req(target_node: AkId) -> ActionRequest {
    ActionRequest {
        action: Ak::ScrollDown,
        target_tree: TreeId::ROOT,
        target_node,
        data: Some(ActionData::ScrollUnit(ScrollUnit::Item)),
    }
}

fn find_id(tree: &TreeUpdate, key: &str) -> AkId {
    tree.nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
        .0
}

#[derive(Default)]
struct DemoState {
    label_a: &'static str,
    show_a: bool,
    show_fade: bool,
    slot_key: &'static str,
    clicks_a: usize,
    clicks_b: usize,
    clicks_slot: usize,
    clicks_fade: usize,
}

impl DemoState {
    fn initial() -> Self {
        Self {
            label_a: "Save",
            show_a: true,
            show_fade: true,
            slot_key: "slot-v1",
            clicks_a: 0,
            clicks_b: 0,
            clicks_slot: 0,
            clicks_fade: 0,
        }
    }
}

fn demo_view(s: &DemoState, _: &mut Cx<DemoState>) -> El {
    let mut root = col().key("root").size(320.0, 240.0);
    if s.show_a {
        root = root.child(
            row()
                .key("btn-a")
                .role("button")
                .label(s.label_a)
                .focusable(true)
                .size(100.0, 30.0)
                .on_press(|st: &mut DemoState| st.clicks_a += 1),
        );
    }
    root = root.child(
        row()
            .key("btn-b")
            .role("button")
            .label("Cancel")
            .focusable(true)
            .size(100.0, 30.0)
            .on_press(|st: &mut DemoState| st.clicks_b += 1),
    );
    if s.show_fade {
        root = root.child(
            row()
                .key("fade-btn")
                .role("button")
                .label("Fade")
                .focusable(true)
                .size(100.0, 30.0)
                .transition(Transition::opacity())
                .on_press(|st: &mut DemoState| st.clicks_fade += 1),
        );
    }
    root.child(
        row()
            .key(s.slot_key)
            .role("button")
            .label(s.slot_key)
            .focusable(true)
            .size(100.0, 30.0)
            .on_press(|st: &mut DemoState| st.clicks_slot += 1),
    )
}

#[test]
fn revisions_stay_monotonic_across_deactivate_pending_activate_and_link_readoption() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.a11y_revision(), SemanticRevision::NONE);

    let mut link1 = AccessibilityLink::new();
    assert_eq!(link1.published_revision(), SemanticRevision::NONE);
    link1.activate();
    let u1 = link1.service(&mut rt, "Demo").expect("initial full tree");
    assert!(u1.tree.is_some());
    let r1 = link1.published_revision();
    assert_eq!(r1, SemanticRevision::new(1));
    assert_eq!(rt.a11y_revision(), r1);

    // Idle frame emits nothing and does not advance revision.
    rt.frame(0.0);
    assert!(link1.service(&mut rt, "Demo").is_none());
    assert_eq!(rt.a11y_revision(), r1);

    rt.update(|s, _| s.label_a = "Apply");
    rt.frame(0.0);
    let u2 = link1.service(&mut rt, "Demo").expect("incremental update");
    assert!(u2.tree.is_none());
    let r2 = link1.published_revision();
    assert!(r2 > r1);
    assert_eq!(rt.a11y_revision(), r2);

    // Deactivation drops A11yTree while keeping the runtime's monotonic counter.
    link1.deactivate();
    assert!(!link1.receive_core(rt.core_mut(), "Demo"));
    assert_eq!(link1.published_revision(), SemanticRevision::NONE);
    assert_eq!(rt.a11y_revision(), r2);
    assert!(rt.a11y_update().is_none());

    // Regression: right after `activate()` and BEFORE the first `update()`, `a11y_revision()`
    // must remain `r2` instead of dipping back to `NONE`.
    link1.activate();
    let _ = link1.receive_core(rt.core_mut(), "Demo");
    assert_eq!(
        rt.a11y_revision(),
        r2,
        "a11y_revision() must never drop back to NONE while activation update is pending",
    );

    let u3 = link1.service(&mut rt, "Demo").expect("reactivated tree");
    assert!(u3.tree.is_some());
    let r3 = link1.published_revision();
    assert!(r3 > r2);
    assert_eq!(rt.a11y_revision(), r3);

    // A brand-new link (reopened surface) drops the old tree and advances revision again.
    drop(link1);
    let mut link2 = AccessibilityLink::new();
    assert_eq!(link2.published_revision(), SemanticRevision::NONE);
    assert!(link2.service(&mut rt, "Demo").is_none());
    assert_eq!(rt.a11y_revision(), r3);
    link2.activate();
    let u4 = link2.service(&mut rt, "Demo").expect("re-adopted tree");
    assert!(u4.tree.is_some());
    let r4 = link2.published_revision();
    assert!(r4 > r3);
    assert_eq!(rt.a11y_revision(), r4);
}

#[test]
fn adapter_click_executes_when_label_changes_between_publish_and_drain() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Demo").expect("initial");
    let r1 = link.published_revision();
    let btn_a = find_id(&initial, "btn-a");

    // 1. In-flight click captured at `r1` arrives after `btn-a`'s label changed and `r2` published.
    rt.update(|s, _| s.label_a = "Save*");
    rt.frame(0.0);
    let _ = link.service(&mut rt, "Demo").expect("relabel update r2");
    let r2 = link.published_revision();
    assert!(r2 > r1);

    link.queue_action_at_revision(click_req(btn_a), r1);
    assert!(link.receive_core(rt.core_mut(), "Demo"));
    rt.frame(0.0);
    assert_eq!(
        rt.state.clicks_a, 1,
        "relabeling a live node within the same generation must not drop its click",
    );

    // 2. Click queued at `r2` while label changes and commits before `service` publishes `r3`,
    //    then drains on the next frame (exercises both intake and drain-time fence checks).
    link.queue_action(click_req(btn_a));
    rt.update(|s, _| s.label_a = "Saving...");
    rt.frame(0.0);
    let _ = link.service(&mut rt, "Demo").expect("relabel update r3");
    assert!(link.published_revision() > r2);
    rt.frame(0.0);
    assert_eq!(
        rt.state.clicks_a, 2,
        "queued adapter click must still execute across same-generation label change and drain",
    );
}

#[test]
fn adapter_double_replace_selected_text_executes_both() {
    struct FieldState {
        edit: TextEdit,
    }
    fn field_view(s: &FieldState, _: &mut Cx<FieldState>) -> El {
        col().key("root").size(320.0, 120.0).child(
            text_input(&s.edit, crate::tok::type_::BODY)
                .key("note")
                .label("Note")
                .size(260.0, 80.0)
                .on_edit(|st: &mut FieldState| &mut st.edit),
        )
    }

    let mut rt = Runtime::new(
        FieldState {
            edit: TextEdit::new(""),
        },
        field_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Editor").expect("initial");
    let r1 = link.published_revision();
    let note_id = find_id(&initial, "note");

    // First dictation/braille chunk tagged `r1` executes and updates value/caret in `r2`.
    link.queue_action_at_revision(replace_req(note_id, "hello"), r1);
    assert!(link.receive_core(rt.core_mut(), "Editor"));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello");
    let _ = link
        .service(&mut rt, "Editor")
        .expect("value/caret update r2");
    assert!(link.published_revision() > r1);

    // Second in-flight chunk STILL tagged `r1` must also execute instead of being dropped.
    link.queue_action_at_revision(replace_req(note_id, " world"), r1);
    assert!(link.receive_core(rt.core_mut(), "Editor"));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world");

    // Two back-to-back chunks queued in the same turn also both apply.
    link.queue_action(replace_req(note_id, "!"));
    link.queue_action(replace_req(note_id, "!"));
    assert!(link.receive_core(rt.core_mut(), "Editor"));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world!!");
}

#[test]
fn adapter_double_scroll_executes_both() {
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").size(240.0, 120.0).child(
            col()
                .key("scroller")
                .size(200.0, 60.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(el().key("tall").size(200.0, 400.0).min_h(400.0)),
        )
    }

    let mut rt = Runtime::new((), scroll_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let mut link = AccessibilityLink::new();
    link.activate();
    let initial = link.service(&mut rt, "Scroll").expect("initial");
    let r1 = link.published_revision();
    let scroller_id = find_id(&initial, "scroller");

    let scroll_y = |rt: &Runtime<()>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("tall"))
            .expect("tall")
            .scrolled[1]
    };
    let y0 = scroll_y(&rt);

    // First scroll at `r1` updates the scroller transform and publishes `r2`.
    link.queue_action_at_revision(scroll_down_item_req(scroller_id), r1);
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    let y1 = scroll_y(&rt);
    assert!(
        y1 > y0,
        "first scroll must advance offset: y0={y0}, y1={y1}"
    );
    let _ = link.service(&mut rt, "Scroll").expect("scroll update r2");
    assert!(link.published_revision() > r1);

    // Second repeat scroll STILL tagged `r1` (e.g. VoiceOver after UIKit returned YES) must run.
    link.queue_action_at_revision(scroll_down_item_req(scroller_id), r1);
    assert!(link.receive_core(rt.core_mut(), "Scroll"));
    rt.frame(1.0 / 60.0);
    let y2 = scroll_y(&rt);
    assert!(
        y2 > y1,
        "second repeat scroll in same generation must advance offset: y1={y1}, y2={y2}",
    );
}

#[test]
fn stale_actions_rejected_for_unmounted_replaced_exiting_and_reset_generations() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let snapshot = rt.accessibility_tree();
    let btn_a = find_id(&snapshot, "btn-a");
    let btn_b = find_id(&snapshot, "btn-b");
    let fade_btn = find_id(&snapshot, "fade-btn");
    let slot_v1 = find_id(&snapshot, "slot-v1");

    // Inactive tree rejects generation-fenced actions.
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(btn_a),
            SemanticActionFence::Generation(SemanticRevision::new(1)),
        ),
        Err(SemanticActionRejection::InactiveTree),
    );

    // Activated before initial publish rejects with ResetPending.
    rt.a11y_activate("Demo");
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(btn_a),
            SemanticActionFence::Generation(SemanticRevision::new(1)),
        ),
        Err(SemanticActionRejection::ResetPending),
    );

    let _ = rt.a11y_update().expect("initial update r1");
    let r1 = rt.a11y_revision();
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(btn_a),
            SemanticActionFence::Generation(SemanticRevision::NONE),
        ),
        Err(SemanticActionRejection::StaleRevision {
            requested: SemanticRevision::NONE,
            current: r1,
        }),
    );
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(btn_a),
            SemanticActionFence::Generation(SemanticRevision::new(99)),
        ),
        Err(SemanticActionRejection::StaleRevision {
            requested: SemanticRevision::new(99),
            current: r1,
        }),
    );
    assert_eq!(
        rt.a11y_action_fenced(&click_req(ROOT), SemanticActionFence::Generation(r1)),
        Err(SemanticActionRejection::NodeUnmounted { target: ROOT }),
    );

    // Exiting node (fading out) is rejected cleanly.
    rt.update(|s, _| s.show_fade = false);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(fade_btn), SemanticActionFence::Generation(r1)),
        Err(SemanticActionRejection::NodeUnmounted { target: fade_btn }),
    );
    assert_eq!(rt.state.clicks_fade, 0);

    // Unmounting `btn-a` rejects both before and after publishing the next update.
    rt.update(|s, _| s.show_a = false);
    rt.frame(0.0);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_a), SemanticActionFence::Generation(r1)),
        Err(SemanticActionRejection::NodeUnmounted { target: btn_a }),
    );
    let _ = rt.a11y_update().expect("unmount update r2");
    let r2 = rt.a11y_revision();
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_a), SemanticActionFence::Generation(r2)),
        Err(SemanticActionRejection::NodeUnmounted { target: btn_a }),
    );

    // Replacing `slot-v1` with `slot-v2` yields a fresh NodeId and rejects stale `slot_v1`.
    rt.update(|s, _| s.slot_key = "slot-v2");
    rt.frame(0.0);
    let _ = rt.a11y_update().expect("replace update r3");
    let r3 = rt.a11y_revision();
    let slot_v2 = find_id(&rt.accessibility_tree(), "slot-v2");
    assert_ne!(slot_v1, slot_v2);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(slot_v1), SemanticActionFence::Generation(r3)),
        Err(SemanticActionRejection::NodeUnmounted { target: slot_v1 }),
    );
    assert!(!rt.a11y_action(&click_req(slot_v1)));
    assert_eq!(
        rt.a11y_action_fenced(&click_req(slot_v2), SemanticActionFence::Generation(r3)),
        Ok(()),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_slot, 1);

    // Queued revisioned click is dropped if the tree deactivates before `rt.frame` drains it.
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::Generation(r3)),
        Ok(()),
    );
    rt.a11y_deactivate();
    rt.frame(0.0);
    assert_eq!(
        rt.state.clicks_b, 0,
        "deactivation must cancel queued revisioned press before frame drain",
    );

    // Same-tree or post-deactivation reset bumps `reset_revision` and rejects prior generations
    // even when `btn-b` retains the identical `NodeId`.
    rt.a11y_activate("Demo");
    let _ = rt.a11y_update().expect("reset update r4");
    let r4 = rt.a11y_revision();
    assert!(r4 > r3);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::Generation(r3)),
        Err(SemanticActionRejection::StaleRevision {
            requested: r3,
            current: r4,
        }),
    );

    // Same-tree `a11y_activate` also advances `reset_revision` and rejects `r4`.
    rt.a11y_activate("Demo");
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::Generation(r4)),
        Err(SemanticActionRejection::ResetPending),
    );
    let _ = rt.a11y_update().expect("second reset r5");
    let r5 = rt.a11y_revision();
    assert!(r5 > r4);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::Generation(r4)),
        Err(SemanticActionRejection::StaleRevision {
            requested: r4,
            current: r5,
        }),
    );

    // Pre-publish `AccessibilityLink::queue_action` is rejected; post-publish succeeds.
    let mut link = AccessibilityLink::new();
    link.queue_action(click_req(btn_b));
    assert!(!link.receive_core(rt.core_mut(), "Demo"));
    link.activate();
    assert!(link.service(&mut rt, "Demo").is_some());
    link.queue_action_at_revision(click_req(btn_b), r5);
    assert!(!link.receive_core(rt.core_mut(), "Demo"));
    link.queue_action(click_req(btn_b));
    assert!(link.receive_core(rt.core_mut(), "Demo"));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_b, 1);
}

#[test]
fn zero_alloc_on_inactive_noop_and_focus_only_frames() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Inactive runtime allocates nothing.
    let before = crate::tooling::test_alloc::allocs();
    assert!(rt.a11y_update().is_none());
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "inactive query must not allocate",
    );

    // 2. Active steady-state no-op turns allocate nothing.
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.service(&mut rt, "Demo").is_some());
    rt.frame(0.0);
    assert!(link.service(&mut rt, "Demo").is_none());

    let before = crate::tooling::test_alloc::allocs();
    for _ in 0..8 {
        assert!(rt.a11y_update().is_none());
        assert!(link.service(&mut rt, "Demo").is_none());
    }
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "steady-state unchanged accessibility turns must perform zero heap allocations",
    );

    // 3. Focus-only fast path allocates zero bytes (test-only full-tree oracle disabled).
    focus_no_commit(&mut rt, "btn-a", false);
    let _guard = CheckSentGuard::disable();
    let before = crate::tooling::test_alloc::allocs();
    let focus_upd = rt.a11y_update().expect("focus-only update");
    let focus_allocs = crate::tooling::test_alloc::allocs() - before;
    assert_eq!(
        focus_allocs, 0,
        "focus-only fast path must allocate zero bytes"
    );
    assert!(focus_upd.nodes.is_empty());
    assert!(rt.core().a11y_last_walk_stats().focus_only);
}

#[test]
fn wide_f64_bounds_and_transform_preserved_past_2_pow_24() {
    const LEAD_ROWS: usize = 10_000;
    const LEAD_H: f32 = 32_000.0;
    const BASE_Y: f64 = (LEAD_ROWS as f64) * (LEAD_H as f64); // 320,000,000.0 (> 2^24)
    const ONE_PT: usize = 10;
    const TAIL_ROWS: usize = 20;

    fn row_h(i: usize) -> f32 {
        if i < LEAD_ROWS {
            LEAD_H
        } else if i < LEAD_ROWS + ONE_PT {
            1.0
        } else {
            32.0
        }
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .role("region")
            .label("feed")
            .size(240.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .instant_changes()
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows_version(1u32)
                    .virtual_rows(
                        LEAD_ROWS + ONE_PT + TAIL_ROWS,
                        32.0,
                        |_: &(), i| format!("r{i}").into(),
                        |_: &(), i| {
                            el().w_full()
                                .h(row_h(i))
                                .role("listitem")
                                .label(format!("item-{i}"))
                        },
                    )
                    .virtual_row_heights(|_: &(), i| row_h(i))
                    .virtual_row_heights_version(1u32),
            )
    }

    let settle = |rt: &mut Runtime<()>| {
        rt.frame(0.0);
        for _ in 0..32 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    };

    let mut rt = Runtime::new((), view, (240.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y_f64("scroll", BASE_Y));
    settle(&mut rt);

    let mut mirror = TreeMirror::default();
    rt.a11y_activate("Wide");
    mirror.apply(&rt.a11y_update().expect("initial wide snapshot"));

    rt.wheel_event(WheelEvent::new(0.0, -1.0).at(40.0, 40.0).precise(true));
    settle(&mut rt);
    mirror.apply(&rt.a11y_update().expect("wide scroll update"));

    let find_label = |lbl: &str| {
        mirror
            .nodes
            .values()
            .find(|n| n.label() == Some(lbl))
            .unwrap_or_else(|| panic!("missing mirrored node labeled {lbl:?}"))
    };
    let tf = find_label("feed")
        .transform()
        .expect("scroller transform")
        .as_coeffs();
    assert_eq!(
        tf,
        [1.0, 0.0, 0.0, 1.0, 0.0, -(BASE_Y + 1.0)],
        "scroller transform must be a pure translation with exact f64 -offset"
    );
    let rows_tf = mirror
        .nodes
        .values()
        .find(|n| n.author_id() == Some("rows"))
        .expect("missing mirrored rows container")
        .transform()
        .expect("rows container transform")
        .as_coeffs();
    assert_eq!(
        rows_tf,
        [1.0, 0.0, 0.0, 1.0, 0.0, BASE_Y],
        "rows container transform must be a pure translation with exact f64 BASE_Y origin"
    );
    let b1 = find_label("item-10001")
        .bounds()
        .expect("item-10001 bounds");
    let b2 = find_label("item-10002")
        .bounds()
        .expect("item-10002 bounds");
    let b3 = find_label("item-10003")
        .bounds()
        .expect("item-10003 bounds");
    assert_eq!(
        (b1.y0, b2.y0, b3.y0),
        (1.0, 2.0, 3.0),
        "items inside transform container keep exact container-local y0"
    );
    assert_eq!(
        (rows_tf[5] + b1.y0, rows_tf[5] + b2.y0, rows_tf[5] + b3.y0),
        (BASE_Y + 1.0, BASE_Y + 2.0, BASE_Y + 3.0),
        "composed scroll-content y0 must preserve exact f64 precision past 2^24"
    );
    assert_eq!(
        (
            tf[5] + rows_tf[5] + b1.y0,
            tf[5] + rows_tf[5] + b2.y0,
            tf[5] + rows_tf[5] + b3.y0,
        ),
        (0.0, 1.0, 2.0),
        "composed screen-space y0 must cancel wide scroll offset exactly"
    );
}

#[test]
fn secure_suppression_modal_isolation_and_portal_owns_preserved() {
    const POPOVERS: OverlayTarget = OverlayTarget::new("popovers");

    struct S {
        secret: TextEdit,
        modal_open: bool,
        portal_open: bool,
        bg_clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut trig = el()
            .key("trig")
            .size(80.0, 28.0)
            .role("button")
            .label("Open")
            .focusable(true)
            .fill(Color::WHITE)
            .on_press(|st: &mut S| st.bg_clicks += 1);
        if s.portal_open {
            trig = trig.portal(
                POPOVERS,
                col()
                    .key("pop")
                    .role("region")
                    .label("Popover")
                    .size(120.0, 48.0)
                    .child(text("Portal item").key("pop-item")),
            );
        }
        let mut root = col()
            .key("root")
            .size(400.0, 300.0)
            .child(trig)
            .child(
                text_input(&s.secret, crate::tok::type_::BODY)
                    .key("pwd")
                    .single_line()
                    .label("Password")
                    .secure()
                    .size(160.0, 28.0),
            )
            .child(
                col()
                    .key("vault")
                    .secure()
                    .label("Vault")
                    .size(120.0, 28.0)
                    .child(text("TOP_SECRET_CHILD")),
            )
            .child(text("Ready").key("status").live_region(LiveRegion::Polite));
        if s.modal_open {
            root = root.child(
                col()
                    .key("dlg")
                    .role("dialog")
                    .label("Confirm")
                    .size(200.0, 120.0)
                    .modal(true, |st: &mut S| st.modal_open = false)
                    .child(
                        el().key("ok")
                            .role("button")
                            .label("OK")
                            .focusable(true)
                            .size(60.0, 24.0),
                    ),
            );
        }
        root.child(
            el().key("pop-host")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .overlay_target(POPOVERS),
        )
    }

    let mut rt = Runtime::new(
        S {
            secret: TextEdit::new("hunter2-secret").secure(),
            modal_open: false,
            portal_open: true,
            bg_clicks: 0,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    for _ in 0..4 {
        rt.frame(0.016);
    }

    let mut mirror = TreeMirror::default();
    rt.a11y_activate("Secure");
    mirror.apply(&rt.a11y_update().expect("initial"));
    mirror.assert_single_parent();
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "portal+secure");

    for node in mirror.nodes.values() {
        assert_ne!(node.value(), Some("hunter2-secret"));
        assert_ne!(node.label(), Some("hunter2-secret"));
        assert_ne!(node.value(), Some("TOP_SECRET_CHILD"));
        assert_ne!(node.label(), Some("TOP_SECRET_CHILD"));
    }

    let (trig_id, trig_node) = mirror.by_key("trig").unwrap();
    let (pop_id, _) = mirror.by_key("pop").unwrap();
    assert_eq!(trig_node.owns(), &[pop_id]);
    assert!(!trig_node.children().contains(&pop_id));
    assert!(
        mirror
            .by_key("pop-host")
            .unwrap()
            .1
            .children()
            .contains(&pop_id)
    );

    // Opening a modal hides background `trig` and rejects fenced clicks targeting it.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.016);
    mirror.apply(&rt.a11y_update().expect("modal open"));
    let r_modal = rt.a11y_revision();
    assert!(mirror.by_key("trig").is_none());
    assert!(mirror.by_key("dlg").is_some());
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(trig_id),
            SemanticActionFence::Generation(r_modal)
        ),
        Err(SemanticActionRejection::NodeUnmounted { target: trig_id }),
    );
    assert_eq!(rt.state.bg_clicks, 0);

    // Closing the modal restores `trig` and preserves single-parent + full-snapshot parity.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.016);
    mirror.apply(&rt.a11y_update().expect("modal close"));
    mirror.assert_single_parent();
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "modal closed");
}
