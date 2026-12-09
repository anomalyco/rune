//! Unit tests for the revisioned `SemanticUpdate` delta contract, monotonic `SemanticRevision`
//! lifecycle, runtime-side stale-action fencing (`NodeCurrent` and `Exact`, intake and execution
//! drain), zero-allocation idle and focus-only paths, wide `f64` scroll bounds past `2^24` pt,
//! secure-subtree suppression, modal isolation, and `El::portal` single-parent / `aria-owns`.

use std::collections::{HashMap, HashSet};

use accesskit::{Action as Ak, ActionRequest, Node as AkNode, NodeId as AkId, TreeId};

use super::AccessibilityLink;
use super::semantic::{
    SemanticActionFence, SemanticActionRejection, SemanticDelta, SemanticRevision, SemanticUpdate,
    SemanticUpdateKind,
};
use super::tests_support::press_key;
use super::tree::{CHECK_SENT, ROOT};
use crate::edit::{Key, TextEdit};
use crate::{
    Color, Cx, El, Env, GrowthSpec, LiveRegion, OverlayTarget, Runtime, ScrollSpec, WheelEvent,
    col, el, row, text, text_input,
};

/// Minimal mirror applying `SemanticUpdate` batches directly (without converting to `TreeUpdate`)
/// to validate `Full`/`Reset` and incremental `Insert`/`Change`/`Remove`/`Focus` semantics.
#[derive(Default)]
struct SemanticMirror {
    revision: SemanticRevision,
    root: Option<AkId>,
    focus: Option<AkId>,
    nodes: HashMap<u64, AkNode>,
}

impl SemanticMirror {
    fn apply(&mut self, update: &SemanticUpdate) {
        assert!(
            !update.revision.is_none(),
            "emitted revisions are always non-zero"
        );
        assert!(
            update.revision > self.revision,
            "revision must be strictly monotonic: {:?} -> {:?}",
            self.revision,
            update.revision,
        );
        match &update.kind {
            SemanticUpdateKind::Full { tree, .. } => {
                self.nodes.clear();
                self.root = Some(tree.root);
                for delta in &update.deltas {
                    match delta {
                        SemanticDelta::Insert { id, node } => {
                            self.nodes.insert(id.0, node.clone());
                        }
                        other => {
                            panic!("Full update must contain only Insert deltas, got {other:?}")
                        }
                    }
                }
            }
            SemanticUpdateKind::Incremental { base } => {
                assert_eq!(
                    *base, self.revision,
                    "incremental base must chain previous revision"
                );
                let mut seen_focus = None;
                for delta in &update.deltas {
                    match delta {
                        SemanticDelta::Insert { id, node } => {
                            let prev = self.nodes.insert(id.0, node.clone());
                            assert!(prev.is_none(), "Insert delta targeted existing node {id:?}");
                        }
                        SemanticDelta::Change { id, node } => {
                            let prev = self.nodes.insert(id.0, node.clone());
                            assert!(prev.is_some(), "Change delta targeted missing node {id:?}");
                        }
                        SemanticDelta::Remove { id } => {
                            let prev = self.nodes.remove(&id.0);
                            assert!(prev.is_some(), "Remove delta targeted missing node {id:?}");
                        }
                        SemanticDelta::Focus { id } => {
                            seen_focus = Some(*id);
                        }
                    }
                }
                if let Some(f) = seen_focus {
                    assert_eq!(f, update.focus, "Focus delta must match update.focus");
                }
            }
        }
        self.focus = Some(update.focus);
        self.revision = update.revision;
    }

    fn by_key(&self, key: &str) -> Option<(AkId, &AkNode)> {
        self.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(&id, n)| (AkId(id), n))
    }

    fn assert_matches_snapshot(&self, snapshot: &accesskit::TreeUpdate, phase: &str) {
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
    core.set_focus(&mut app, Some(path), keyboard);
}

fn click_req(target_node: AkId) -> ActionRequest {
    ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    }
}

#[derive(Default)]
struct DemoState {
    label_a: &'static str,
    show_extra: bool,
    slot_key: &'static str,
    clicks_a: usize,
    clicks_b: usize,
    clicks_slot: usize,
    show_a: bool,
}

impl DemoState {
    fn initial() -> Self {
        Self {
            label_a: "Save",
            show_extra: false,
            slot_key: "slot-v1",
            clicks_a: 0,
            clicks_b: 0,
            clicks_slot: 0,
            show_a: true,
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
    if s.show_extra {
        root = root.child(
            row()
                .key("extra")
                .role("button")
                .label("Extra")
                .focusable(true)
                .size(100.0, 30.0),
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
fn full_reset_and_incremental_insert_change_remove_focus_deltas() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.a11y_revision(), SemanticRevision::NONE);
    assert!(rt.a11y_semantic_update().is_none());

    let mut mirror = SemanticMirror::default();
    rt.a11y_activate("Demo");

    // 1. Initial activation emits Full { reset: false } at r1.
    let u1 = rt.a11y_semantic_update().expect("initial full update");
    assert!(u1.is_full());
    assert!(!u1.is_reset());
    assert_eq!(u1.base_revision(), None);
    assert_eq!(u1.revision, SemanticRevision::new(1));
    mirror.apply(&u1);
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "initial");

    // `into_tree_update()` keeps exact node list and tree metadata.
    let ak_u1 = u1.clone().into_tree_update();
    assert!(ak_u1.tree.is_some());
    assert_eq!(ak_u1.nodes.len(), u1.deltas.len());
    assert_eq!(ak_u1.focus, u1.focus);

    // 2. Idle frame produces None without advancing revision.
    rt.frame(0.0);
    assert!(rt.a11y_semantic_update().is_none());
    assert_eq!(rt.a11y_revision(), u1.revision);

    // 3. Label mutation emits Incremental Change delta for `btn-a`.
    let btn_a_id = mirror.by_key("btn-a").unwrap().0;
    rt.update(|s, _| s.label_a = "Delete");
    rt.frame(0.0);
    let u2 = rt.a11y_semantic_update().expect("label change delta");
    assert!(!u2.is_full());
    assert_eq!(u2.base_revision(), Some(u1.revision));
    assert_eq!(u2.revision, SemanticRevision::new(2));
    assert!(u2.deltas.iter().any(|d| matches!(
        d,
        SemanticDelta::Change { id, node } if *id == btn_a_id && node.label() == Some("Delete")
    )));
    assert!(
        !u2.deltas
            .iter()
            .any(|d| matches!(d, SemanticDelta::Remove { .. }))
    );
    mirror.apply(&u2);
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "change");

    // 4. Mounting a child emits Insert delta for `extra`.
    rt.update(|s, _| s.show_extra = true);
    rt.frame(0.0);
    let u3 = rt.a11y_semantic_update().expect("insert delta");
    assert_eq!(u3.base_revision(), Some(u2.revision));
    assert!(u3.deltas.iter().any(|d| matches!(
        d,
        SemanticDelta::Insert { node, .. } if node.author_id() == Some("extra")
    )));
    mirror.apply(&u3);
    let extra_id = mirror.by_key("extra").unwrap().0;
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "insert");

    // 5. Removing `extra` emits Remove delta with `extra_id`.
    rt.update(|s, _| s.show_extra = false);
    rt.frame(0.0);
    let u4 = rt.a11y_semantic_update().expect("remove delta");
    assert_eq!(u4.base_revision(), Some(u3.revision));
    assert!(
        u4.deltas
            .iter()
            .any(|d| *d == SemanticDelta::Remove { id: extra_id })
    );
    let ak_u4 = u4.clone().into_tree_update();
    assert!(ak_u4.tree.is_none());
    assert!(ak_u4.nodes.iter().all(|(id, _)| *id != extra_id));
    mirror.apply(&u4);
    assert!(mirror.by_key("extra").is_none());
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "remove");

    // 6. Commit-free focus move hits the focus-only fast path and emits one Focus delta.
    let btn_b_id = mirror.by_key("btn-b").unwrap().0;
    focus_no_commit(&mut rt, "btn-a", false);
    let u5 = rt.a11y_semantic_update().expect("focus-only delta");
    assert_eq!(u5.base_revision(), Some(u4.revision));
    assert_eq!(u5.focus, btn_a_id);
    assert_eq!(u5.deltas, vec![SemanticDelta::Focus { id: btn_a_id }]);
    assert!(rt.core().a11y_last_walk_stats().focus_only);
    let ak_u5 = u5.clone().into_tree_update();
    assert!(ak_u5.nodes.is_empty());
    assert_eq!(ak_u5.focus, btn_a_id);
    mirror.apply(&u5);
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "focus-only");

    // Tab commits via KeyOutcome::Handled and still emits a Focus delta on the incremental walk.
    press_key(&mut rt, Key::Tab);
    let u5b = rt.a11y_semantic_update().expect("tab focus delta");
    assert_eq!(u5b.base_revision(), Some(u5.revision));
    assert_eq!(u5b.focus, btn_b_id);
    assert_eq!(u5b.deltas, vec![SemanticDelta::Focus { id: btn_b_id }]);
    mirror.apply(&u5b);
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "tab-focus");

    // 7. Re-activation on an active tree emits Full { reset: true } with strictly higher revision.
    rt.a11y_activate("Demo");
    let u6 = rt.a11y_semantic_update().expect("reset snapshot");
    assert!(u6.is_full());
    assert!(u6.is_reset());
    assert_eq!(u6.base_revision(), None);
    assert!(u6.revision > u5b.revision);
    mirror.apply(&u6);
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "reset");
}

#[test]
fn revisions_stay_monotonic_across_deactivate_reactivate_and_link_readoption() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut link1 = AccessibilityLink::new();
    assert_eq!(link1.published_revision(), SemanticRevision::NONE);
    link1.activate();
    let u1 = link1.service_semantic(&mut rt, "Demo").expect("initial");
    assert!(!u1.is_reset());
    assert_eq!(link1.published_revision(), u1.revision);

    rt.update(|s, _| s.label_a = "Apply");
    rt.frame(0.0);
    let u2 = link1
        .service_semantic(&mut rt, "Demo")
        .expect("incremental");
    assert!(u2.revision > u1.revision);
    assert_eq!(link1.published_revision(), u2.revision);

    // Deactivation drops A11yTree but keeps the runtime's monotonic counter.
    link1.deactivate();
    assert!(!link1.receive_core(rt.core_mut(), "Demo"));
    assert_eq!(link1.published_revision(), SemanticRevision::NONE);
    assert_eq!(rt.a11y_revision(), u2.revision);
    assert!(rt.a11y_semantic_update().is_none());

    // Reactivating on the same link emits a Reset snapshot at a strictly higher revision.
    link1.activate();
    let u3 = link1
        .service_semantic(&mut rt, "Demo")
        .expect("reactivated");
    assert!(u3.is_reset());
    assert!(u3.revision > u2.revision);
    assert_eq!(link1.published_revision(), u3.revision);

    // A brand-new link (reopened surface) drops the old tree and advances revision again.
    drop(link1);
    let mut link2 = AccessibilityLink::new();
    assert_eq!(link2.published_revision(), SemanticRevision::NONE);
    assert!(link2.service_semantic(&mut rt, "Demo").is_none());
    link2.activate();
    let u4 = link2.service_semantic(&mut rt, "Demo").expect("re-adopted");
    assert!(u4.is_reset());
    assert!(u4.revision > u3.revision);
    assert_eq!(link2.published_revision(), u4.revision);
}

#[test]
fn stale_actions_are_rejected_for_unmounted_replaced_reset_and_rerevisioned_nodes() {
    let mut rt = Runtime::new(
        DemoState::initial(),
        demo_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let initial_tree = rt.accessibility_tree();
    let find_id = |tree: &accesskit::TreeUpdate, key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .unwrap()
            .0
    };
    let btn_a = find_id(&initial_tree, "btn-a");
    let btn_b = find_id(&initial_tree, "btn-b");
    let slot_v1 = find_id(&initial_tree, "slot-v1");

    // Inactive tree rejects revisioned actions.
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), SemanticRevision::new(1)),
        Err(SemanticActionRejection::InactiveTree),
    );
    assert_eq!(
        rt.a11y_action_fenced(
            &click_req(btn_a),
            SemanticActionFence::NodeCurrent(SemanticRevision::new(1))
        ),
        Err(SemanticActionRejection::InactiveTree),
    );

    // Activated before initial publish rejects with ResetPending.
    rt.a11y_activate("Demo");
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), SemanticRevision::new(1)),
        Err(SemanticActionRejection::ResetPending),
    );

    let u1 = rt.a11y_semantic_update().expect("r1");
    let r1 = u1.revision;
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), SemanticRevision::NONE),
        Err(SemanticActionRejection::StaleRevision {
            requested: SemanticRevision::NONE,
            current: r1
        }),
    );
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), SemanticRevision::new(99)),
        Err(SemanticActionRejection::StaleRevision {
            requested: SemanticRevision::new(99),
            current: r1
        }),
    );
    assert_eq!(
        rt.a11y_action_at(&click_req(ROOT), r1),
        Err(SemanticActionRejection::NodeUnmounted { target: ROOT }),
    );

    // Valid Exact action runs cleanly.
    assert_eq!(rt.a11y_action_at(&click_req(btn_a), r1), Ok(()));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_a, 1);

    // Re-revision `btn-a` while leaving sibling `btn-b` untouched.
    rt.update(|s, _| s.label_a = "Confirm");
    rt.frame(0.0);
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), r1),
        Err(SemanticActionRejection::UnpublishedCommit { current: r1 }),
    );
    let u2 = rt.a11y_semantic_update().expect("r2");
    let r2 = u2.revision;

    // Exact(r1) rejects both; NodeCurrent(r1) rejects modified `btn-a` but accepts unchanged `btn-b`.
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), r1),
        Err(SemanticActionRejection::StaleRevision {
            requested: r1,
            current: r2
        }),
    );
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_b), r1),
        Err(SemanticActionRejection::StaleRevision {
            requested: r1,
            current: r2
        }),
    );
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_a), SemanticActionFence::NodeCurrent(r1)),
        Err(SemanticActionRejection::NodeReRevisioned {
            target: btn_a,
            requested: r1,
            node_revision: r2
        }),
    );
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::NodeCurrent(r1)),
        Ok(()),
    );
    rt.frame(0.0);
    assert_eq!((rt.state.clicks_a, rt.state.clicks_b), (1, 1));

    // Unmounting `btn-a` rejects immediately (both before and after publishing r3).
    rt.update(|s, _| s.show_a = false);
    rt.frame(0.0);
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), r2),
        Err(SemanticActionRejection::NodeUnmounted { target: btn_a }),
    );
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_a), SemanticActionFence::NodeCurrent(r2)),
        Err(SemanticActionRejection::NodeUnmounted { target: btn_a }),
    );
    let u3 = rt.a11y_semantic_update().expect("r3");
    let r3 = u3.revision;
    assert_eq!(
        rt.a11y_action_at(&click_req(btn_a), r3),
        Err(SemanticActionRejection::NodeUnmounted { target: btn_a }),
    );

    // Replacing `slot-v1` with `slot-v2` produces a fresh NodeId and rejects stale `slot_v1`.
    rt.update(|s, _| s.slot_key = "slot-v2");
    rt.frame(0.0);
    let u4 = rt.a11y_semantic_update().expect("r4");
    let r4 = u4.revision;
    let slot_v2 = find_id(&rt.accessibility_tree(), "slot-v2");
    assert_ne!(slot_v1, slot_v2);
    assert!(
        u4.deltas
            .iter()
            .any(|d| *d == SemanticDelta::Remove { id: slot_v1 })
    );
    assert!(
        u4.deltas
            .iter()
            .any(|d| matches!(d, SemanticDelta::Insert { id, .. } if *id == slot_v2))
    );
    assert_eq!(
        rt.a11y_action_at(&click_req(slot_v1), r4),
        Err(SemanticActionRejection::NodeUnmounted { target: slot_v1 }),
    );
    assert_eq!(
        rt.a11y_action_fenced(&click_req(slot_v1), SemanticActionFence::NodeCurrent(r3)),
        Err(SemanticActionRejection::NodeUnmounted { target: slot_v1 }),
    );
    assert!(!rt.a11y_action(&click_req(slot_v1)));
    assert_eq!(rt.a11y_action_at(&click_req(slot_v2), r4), Ok(()));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_slot, 1);

    // Clicking `slot-v2` committed a frame; publish its revision before issuing the next Exact fence.
    let r4b = rt.a11y_semantic_update().expect("r4b").revision;
    assert!(r4b > r4);

    // Queued revisioned click is dropped if the tree deactivates before `rt.frame` drains it.
    assert_eq!(rt.a11y_action_at(&click_req(btn_b), r4b), Ok(()));
    rt.a11y_deactivate();
    rt.frame(0.0);
    assert_eq!(
        rt.state.clicks_b, 1,
        "deactivation must cancel queued revisioned press"
    );

    // After reactivation (reset), `r4b` is rejected even for `btn-b`'s identical NodeId.
    rt.a11y_activate("Demo");
    let u5 = rt.a11y_semantic_update().expect("r5");
    let r5 = u5.revision;
    assert!(u5.is_reset() && r5 > r4b);
    assert_eq!(
        rt.a11y_action_fenced(&click_req(btn_b), SemanticActionFence::NodeCurrent(r4b)),
        Err(SemanticActionRejection::StaleRevision {
            requested: r4b,
            current: r5,
        }),
    );
    assert_eq!(rt.state.clicks_b, 1);

    // AccessibilityLink tags `queue_action` with its published revision and rejects pre-publish actions.
    let mut link = AccessibilityLink::new();
    link.queue_action(click_req(btn_b));
    assert!(!link.receive_core(rt.core_mut(), "Demo"));
    link.activate();
    let u6 = link.service_semantic(&mut rt, "Demo").expect("r6");
    link.queue_action_at(click_req(btn_b), r5);
    assert!(!link.receive_core(rt.core_mut(), "Demo"));
    link.queue_action_for_node(click_req(btn_b), r5);
    assert!(!link.receive_core(rt.core_mut(), "Demo"));
    link.queue_action(click_req(btn_b));
    assert!(link.receive_core(rt.core_mut(), "Demo"));
    rt.frame(0.0);
    assert_eq!(rt.state.clicks_b, 2);
    assert_eq!(link.published_revision(), u6.revision);
}

#[test]
fn zero_alloc_on_inactive_noop_and_accesskit_focus_only_frames() {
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
    assert!(rt.a11y_semantic_update().is_none());
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "inactive queries must not allocate"
    );

    // 2. Active steady-state no-op turns allocate nothing on both TreeUpdate and SemanticUpdate.
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.service_semantic(&mut rt, "Demo").is_some());
    rt.frame(0.0);
    assert!(link.service_semantic(&mut rt, "Demo").is_none());

    let before = crate::tooling::test_alloc::allocs();
    for _ in 0..8 {
        assert!(rt.a11y_update().is_none());
        assert!(rt.a11y_semantic_update().is_none());
        assert!(link.service(&mut rt, "Demo").is_none());
        assert!(link.service_semantic(&mut rt, "Demo").is_none());
    }
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "steady-state unchanged accessibility turns must perform zero heap allocations",
    );

    // 3. Focus-only fast path on `a11y_update()` allocates zero bytes (disabling the test-only
    //    full-tree oracle so only production update code is measured).
    focus_no_commit(&mut rt, "btn-a", false);
    let _guard = CheckSentGuard::disable();
    let before = crate::tooling::test_alloc::allocs();
    let focus_upd = rt.a11y_update().expect("focus-only update");
    let focus_allocs = crate::tooling::test_alloc::allocs() - before;
    assert_eq!(
        focus_allocs, 0,
        "AccessKit focus-only fast path must allocate zero bytes"
    );
    assert!(focus_upd.nodes.is_empty());
    assert!(rt.core().a11y_last_walk_stats().focus_only);
}

#[test]
fn semantic_update_preserves_f64_bounds_and_transform_past_2_pow_24() {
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

    let mut mirror = SemanticMirror::default();
    rt.a11y_activate("Wide");
    let u1 = rt.a11y_semantic_update().expect("initial wide snapshot");
    mirror.apply(&u1);

    rt.wheel_event(WheelEvent::new(0.0, -1.0).at(40.0, 40.0).precise(true));
    settle(&mut rt);
    let u2 = rt.a11y_semantic_update().expect("wide scroll delta");
    assert_eq!(u2.base_revision(), Some(u1.revision));
    mirror.apply(&u2);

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
        tf[5],
        -(BASE_Y + 1.0),
        "scroller transform must keep exact f64 -offset"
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
        (BASE_Y + 1.0, BASE_Y + 2.0, BASE_Y + 3.0)
    );
}

#[test]
fn semantic_update_preserves_secure_suppression_modal_isolation_and_portal_owns() {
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

    let mut mirror = SemanticMirror::default();
    rt.a11y_activate("Secure");
    let u1 = rt.a11y_semantic_update().expect("initial");
    mirror.apply(&u1);
    mirror.assert_single_parent();
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "portal+secure");

    // Secure input value and secure-container descendant text must never appear in deltas.
    for node in mirror.nodes.values() {
        assert_ne!(node.value(), Some("hunter2-secret"));
        assert_ne!(node.label(), Some("hunter2-secret"));
        assert_ne!(node.value(), Some("TOP_SECRET_CHILD"));
        assert_ne!(node.label(), Some("TOP_SECRET_CHILD"));
    }

    // Portal stays single-parented under `pop-host` and referenced via `owns` on `trig`.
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

    // Opening a modal removes background `trig` and rejects fenced clicks targeting it.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.016);
    let u2 = rt.a11y_semantic_update().expect("modal open");
    assert!(
        u2.deltas
            .iter()
            .any(|d| *d == SemanticDelta::Remove { id: trig_id })
    );
    mirror.apply(&u2);
    assert!(mirror.by_key("trig").is_none());
    assert!(mirror.by_key("dlg").is_some());
    assert_eq!(
        rt.a11y_action_at(&click_req(trig_id), u2.revision),
        Err(SemanticActionRejection::NodeUnmounted { target: trig_id }),
    );
    assert_eq!(rt.state.bg_clicks, 0);

    // Closing the modal restores `trig` via Insert and keeps single-parent + parity intact.
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.016);
    let u3 = rt.a11y_semantic_update().expect("modal close");
    assert!(
        u3.deltas
            .iter()
            .any(|d| matches!(d, SemanticDelta::Insert { id, .. } if *id == trig_id))
    );
    mirror.apply(&u3);
    mirror.assert_single_parent();
    mirror.assert_matches_snapshot(&rt.accessibility_tree(), "modal closed");
}
