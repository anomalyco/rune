use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::edit::{Key, KeyEvent};
use crate::frame::stage::{FrameStage, StageBoundary, new_host_observability};
use crate::rewind::Rewind;
use crate::{
    App, AppSpec, Color, Cx, El, Env, Mods, Runtime, TextEdit, TextStyle, Transition, col, el,
    memo, text, text_input,
};

#[test]
fn flatten_propagates_in_secure_top_down_from_secure_redacted_and_input_ancestors() {
    struct FormState {
        secret_edit: TextEdit,
    }

    fn form_view(s: &FormState, _: &mut Cx<FormState>) -> El {
        let mut redacted_parent = text("masked-parent").key("redacted-parent");
        redacted_parent.static_text_mut().unwrap().redacted = true;
        let redacted_parent = redacted_parent
            .child(
                el().key("redacted-child")
                    .child(el().key("redacted-grandchild").trace_name("redacted_leaf")),
            )
            .portal("portal-host", el().key("redacted-portal-child"));

        col()
            .key("root")
            .size(320.0, 240.0)
            .child(el().key("portal-host").overlay_target("portal-host"))
            .child(
                el().key("public-branch")
                    .child(el().key("public-leaf").trace_name("public_leaf")),
            )
            .child(
                el().key("secure-branch").secure().child(
                    el().key("secure-mid")
                        .child(el().key("secure-deep").trace_name("secure_deep")),
                ),
            )
            .child(redacted_parent)
            .child(
                text_input(&s.secret_edit, TextStyle::new(14.0, 400.0))
                    .key("secure-input")
                    .w(120.0)
                    .h(24.0),
            )
    }

    let mut secret_edit = TextEdit::new("hunter2");
    secret_edit.set_secure(true);
    let mut rt = Runtime::new(
        FormState { secret_edit },
        form_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);

    let by_key = |rt: &Runtime<FormState>, k: &str| {
        rt.tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(k))
            .unwrap_or_else(|| panic!("missing key {k}"))
    };

    for public_key in ["root", "portal-host", "public-branch", "public-leaf"] {
        let idx = by_key(&rt, public_key);
        assert!(
            !rt.tree.nodes[idx].in_secure(),
            "{public_key} must not have IN_SECURE"
        );
        assert!(!rt.tree.node_is_secure(idx));
        assert!(!types::TreeState::node_is_secure_in(&rt.tree.nodes, idx));
    }

    for secure_key in [
        "secure-branch",
        "secure-mid",
        "secure-deep",
        "redacted-parent",
        "redacted-child",
        "redacted-grandchild",
        "redacted-portal-child",
        "secure-input",
    ] {
        let idx = by_key(&rt, secure_key);
        assert!(
            rt.tree.nodes[idx].in_secure(),
            "{secure_key} must propagate IN_SECURE"
        );
        assert!(rt.tree.node_is_secure(idx));
        assert!(types::TreeState::node_is_secure_in(&rt.tree.nodes, idx));
    }
}

#[test]
fn has_secure_nodes_and_record_rewind_redact_memo_and_exiting_children_under_toggled_parent() {
    struct SecState {
        secure: bool,
        show_vault: bool,
        show_child: bool,
        tick: u32,
        rewind: Rewind,
    }

    fn sec_view(s: &SecState, _: &mut Cx<SecState>) -> El {
        let mut root = col()
            .key("root")
            .size(240.0, 160.0)
            .child(el().key("public-peer").size(80.0, 20.0).fill(Color::WHITE));
        if s.show_vault {
            let mut vault = col().key("vault").size(160.0, 100.0).child(memo(
                "vault-memo-slot",
                s.tick,
                || {
                    el().key("memo-inside-vault")
                        .trace_name("memo_inside_vault_trace")
                        .size(80.0, 20.0)
                        .fill(Color::WHITE)
                },
            ));
            if s.secure {
                vault = vault.secure();
            }
            if s.show_child {
                vault = vault.child(
                    el().key("departing-secret")
                        .trace_name("departing_secret_trace")
                        .size(120.0, 24.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity()),
                );
            }
            root = root.child(vault);
        }
        root
    }

    let mut rt = Runtime::new(
        SecState {
            secure: false,
            show_vault: true,
            show_child: true,
            tick: 0,
            rewind: Rewind::new(),
        },
        sec_view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
    let before = rt.state.rewind.snapshot_clip();
    assert!(
        before
            .names
            .iter()
            .any(|n| n.as_str() == "memo_inside_vault_trace")
    );
    assert!(
        before
            .names
            .iter()
            .any(|n| n.as_str() == "departing_secret_trace")
    );

    // Turn `vault` secure while keeping `s.tick == 0` (testing memoized child inside `vault`) and
    // starting `departing-secret`'s exit animation in the same commit.
    rt.update(|s, _| {
        s.secure = true;
        s.show_child = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    for key in ["vault", "memo-inside-vault", "departing-secret"] {
        let idx = rt
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected {key} in tree"));
        assert!(
            rt.tree.nodes[idx].in_secure(),
            "{key} must have IN_SECURE under newly secured vault"
        );
        assert!(rt.tree.node_is_secure(idx));
    }
    for i in 0..rt.tree.nodes.len() {
        assert_eq!(
            rt.tree.node_is_secure(i),
            types::TreeState::node_is_secure_in(&rt.tree.nodes, i),
            "node_is_secure diverged at index {i}"
        );
    }
    let mid_exit = rt.state.rewind.snapshot_clip();
    assert!(mid_exit.names.iter().any(|n| n.as_str() == "public-peer"));
    assert!(
        mid_exit.names.iter().all(|n| {
            !n.as_str().contains("vault")
                && !n.as_str().contains("memo_inside_vault_trace")
                && !n.as_str().contains("departing_secret_trace")
        }),
        "memo child and exiting child under newly secured parent must be scrubbed: {:?}",
        mid_exit.names
    );

    // Toggle `vault` back to non-secure with `s.tick == 0`: memo child must lose `IN_SECURE`,
    // then unmount `vault` and let exits finish so `has_secure_nodes` clears.
    rt.update(|s, _| s.secure = false);
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if !rt
            .tree
            .nodes
            .iter()
            .any(|n| n.key.as_deref() == Some("departing-secret"))
        {
            break;
        }
    }
    let memo_idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("memo-inside-vault"))
        .unwrap();
    assert!(!rt.tree.nodes[memo_idx].in_secure());
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);

    rt.update(|s, _| s.show_vault = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.has_secure_nodes);
}

#[test]
fn in_place_focus_sync_promotes_secure_input_without_commit_and_invalidates_prev_summary() {
    struct FocusSecState {
        first: TextEdit,
        second: TextEdit,
        tick: u32,
        rewind: Rewind,
    }

    fn focus_sec_view(s: &FocusSecState, _: &mut Cx<FocusSecState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(280.0, 140.0)
            .child(
                text_input(&s.first, style)
                    .key("plain-first")
                    .size(200.0, 28.0)
                    .local_only(true)
                    .on_edit(|st: &mut FocusSecState| &mut st.first),
            )
            .child(memo("second-slot", s.tick, || {
                // Rebuilt only when `s.tick` changes; initial mount is non-secure.
                el().key("memo-wrap").size(220.0, 36.0)
            }))
            .child(
                text_input(&s.second, style)
                    .key("promoted-second")
                    .size(200.0, 28.0)
                    .local_only(true)
                    .on_edit(|st: &mut FocusSecState| &mut st.second),
            )
    }

    let mut first = TextEdit::new("alpha");
    first.focused = true;
    let second = TextEdit::new("hunter2");
    let mut rt = Runtime::new(
        FocusSecState {
            first,
            second,
            tick: 0,
            rewind: Rewind::new(),
        },
        focus_sec_view,
        (280.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);
    assert!(
        rt.state
            .rewind
            .snapshot_clip()
            .names
            .iter()
            .any(|n| n.as_str() == "promoted-second")
    );

    let commits_before = rt.stats.commits;
    // Mutate `second` to secure in app state WITHOUT marking a commit dirty, then Tab focus into
    // `promoted-second` (which is `local_only()`, so `sync_input_focus` mutates the mounted `Node`
    // in place with zero rebuild commits!).
    rt.state.second.set_secure(true);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    assert_eq!(
        rt.stats.commits, commits_before,
        "local_only Tab focus move must not run a commit"
    );

    let second_idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("promoted-second"))
        .unwrap();
    let second_path = rt.tree.nodes[second_idx].path.to_string();
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    assert!(rt.tree.nodes[second_idx].in_secure());
    assert!(rt.tree.node_is_secure(second_idx));
    assert!(rt.element_is_secure(&second_path));

    // Recording a frame without committing scrubs the newly secured input's interned tape name.
    rt.record_rewind();
    assert!(
        rt.state
            .rewind
            .snapshot_clip()
            .names
            .iter()
            .all(|n| !n.as_str().contains("promoted-second")),
        "in-place secure promotion must scrub Rewind immediately without waiting for commit"
    );

    // A subsequent commit keeps `has_secure_nodes == true` because `prev_summary` was invalidated.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    assert!(rt.element_is_secure(&second_path));
}

#[test]
fn prune_exited_attributes_work_to_apply_frame_stage_only_when_nodes_exist() {
    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let spec = AppSpec::new("prune-stage", (200.0, 120.0), || true, |_, _| el());
    let mut app = App::new(spec).on_frame_stage(move |ev| {
        sink.borrow_mut().push((ev.stage(), ev.boundary()));
    });
    let obs = new_host_observability(app.observability.take(), Some("main"));

    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col()
            .key("root")
            .size(200.0, 120.0)
            .children(present.then(|| {
                el().key("fading-box")
                    .size(80.0, 24.0)
                    .transition(Transition::opacity())
            }))
    }

    let mut rt = Runtime::new(true, view, (200.0, 120.0), Env::new(true, 1.0));
    let saved_nodes = std::mem::take(&mut rt.tree.nodes);
    {
        let _scope = obs.scope_stages(Some(1));
        rt.prune_exited();
    }
    assert!(
        events.borrow().is_empty(),
        "empty tree prune_exited must not emit Apply stage: {:?}",
        *events.borrow()
    );
    rt.tree.nodes = saved_nodes;

    rt.frame(0.0);
    let fading_id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("fading-box"))
        .unwrap()
        .id;

    rt.update(|present, _| *present = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_exiting(fading_id));

    let mut saw_prune_apply = false;
    for step in 0..180u64 {
        events.borrow_mut().clear();
        let was_present = rt.tree.nodes.iter().any(|n| n.id == fading_id);
        {
            let _scope = obs.scope_stages(Some(10 + step));
            rt.frame(1.0 / 60.0);
        }
        let still_present = rt.tree.nodes.iter().any(|n| n.id == fading_id);
        if was_present && !still_present {
            let apply_events: Vec<_> = events
                .borrow()
                .iter()
                .copied()
                .filter(|&(stage, _)| stage == FrameStage::Apply)
                .collect();
            assert_eq!(
                apply_events,
                vec![
                    (FrameStage::Apply, StageBoundary::Begin),
                    (FrameStage::Apply, StageBoundary::End),
                ],
                "delayed exit prune frame must emit balanced Apply stage boundaries"
            );
            saw_prune_apply = true;
            break;
        }
    }
    assert!(saw_prune_apply, "fading-box exit must finish and prune");
}
