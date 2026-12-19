//! Tests for delegated accessibility text actions (`El::a11y_text_actions` and
//! `El::on_a11y_text_action`) on unbound `text_input` providers (#9766).

use rune_a11y::{
    Action as Ak, ActionData, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler,
    NodeId, Role, TextPosition, TextSelection, TreeId, TreeUpdate,
};
use rune_json::json;

use super::actions::{A11yAct, DelegateTextAct, DelegateTextPayload, MAX_DELEGATED_TEXT_BYTES};
use super::semantic::{SemanticActionFence, SemanticActionRejection};
use super::tests_support::{ak_node, press_key};
use super::tree::{element_id, split_id};
use super::{Actions, Activation, Deactivation};
use crate::edit::Key;
use crate::runtime::web_ext::WebA11yTreeMirrorCoreExt;
use crate::{
    A11yTextAction, AccessibilityLink, Cursor, Cx, El, Env, OverlayTarget, Runtime, TextEdit,
    TextStyle, Tx, col, el, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0)
}

fn sel_data(a_node: NodeId, anchor: usize, f_node: NodeId, focus: usize) -> Option<ActionData> {
    Some(ActionData::SetTextSelection(TextSelection {
        anchor: TextPosition {
            node: a_node,
            character_index: anchor,
        },
        focus: TextPosition {
            node: f_node,
            character_index: focus,
        },
    }))
}

fn first_run_id(tree: &TreeUpdate, key: &str) -> NodeId {
    let (_, node) = ak_node(tree, key);
    node.children()
        .iter()
        .copied()
        .find(|cid| {
            tree.nodes
                .iter()
                .any(|(id, n)| id == cid && n.role() == Role::TextRun)
        })
        .expect("unbound text_input emits a TextRun child")
}

#[test]
fn action_bits_implicit_read_only_and_incremental_updates() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        bound: TextEdit,
        declared: Option<Vec<Ak>>,
        with_handler: bool,
        read_only_self: bool,
        read_only_parent: bool,
        bound_hits: usize,
        box_hits: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut ed = text_input(&s.edit, style())
            .key("ed")
            .label("Doc")
            .size(160.0, 28.0);
        if let Some(ref acts) = s.declared {
            ed = ed.a11y_text_actions(acts);
        }
        if s.with_handler {
            ed = ed.on_a11y_text_action(|_: &mut State, _, _| true);
        }
        if s.read_only_self {
            ed = ed.read_only(true);
        }
        let mut wrap = col().child(ed);
        if s.read_only_parent {
            wrap = wrap.read_only(true);
        }
        let bound = text_input(&s.bound, style())
            .key("bound")
            .label("Bound")
            .size(160.0, 28.0)
            .on_edit(|s: &mut State| &mut s.bound)
            .a11y_text_actions(&[Ak::SetValue])
            .on_a11y_text_action(|s: &mut State, _, _| {
                s.bound_hits += 1;
                true
            });
        let plain_box = el()
            .key("box")
            .role("textbox")
            .label("Box")
            .size(160.0, 28.0)
            .a11y_text_actions(&[Ak::SetValue, Ak::SetTextSelection])
            .on_a11y_text_action(|s: &mut State, _, _| {
                s.box_hits += 1;
                true
            });
        col().child(wrap).child(bound).child(plain_box)
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("hello"),
            bound: TextEdit::new("old"),
            ..State::default()
        },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Also exercise incremental AccessibilityLink updates alongside snapshots.
    let mut link = AccessibilityLink::new();
    link.activate();
    assert!(link.service(&mut rt, "Window").is_some());

    // Baseline unbound text_input: read-only, no text actions.
    let tree = rt.accessibility_tree();
    let (_, ed) = ak_node(&tree, "ed");
    assert!(ed.is_read_only());
    assert!(!ed.supports_action(Ak::SetTextSelection));
    assert!(!ed.supports_action(Ak::ReplaceSelectedText));
    assert!(!ed.supports_action(Ak::SetValue));

    // Non-text_input ignores a11y_text_actions / on_a11y_text_action.
    let (_, bx) = ak_node(&tree, "box");
    assert!(!bx.supports_action(Ak::SetValue) && !bx.supports_action(Ak::SetTextSelection));
    assert!(!rt.accessibility_action("box", Ak::SetValue, Some(ActionData::Value("x".into()))));

    // Declared actions without a handler neither advertise nor clear implicit read_only.
    rt.update(|s, _| {
        s.declared = Some(vec![
            Ak::SetTextSelection,
            Ak::ReplaceSelectedText,
            Ak::SetValue,
        ]);
    });
    rt.frame(0.0);
    let snap = rt.accessibility_tree();
    let (_, ed) = ak_node(&snap, "ed");
    assert!(ed.is_read_only());
    assert!(!ed.supports_action(Ak::SetTextSelection));
    assert!(!ed.supports_action(Ak::ReplaceSelectedText));
    assert!(!ed.supports_action(Ak::SetValue));
    assert!(!rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value("x".into()))));

    // Handler without declared actions advertises nothing and stays read-only.
    rt.update(|s, _| {
        s.declared = None;
        s.with_handler = true;
    });
    rt.frame(0.0);
    let snap = rt.accessibility_tree();
    let (_, ed) = ak_node(&snap, "ed");
    assert!(ed.is_read_only());
    assert!(!ed.supports_action(Ak::SetTextSelection));

    // Selection-only (plus unsupported variants): stays read-only, omits Click/edit actions.
    rt.update(|s, _| {
        s.declared = Some(vec![Ak::SetTextSelection, Ak::Click, Ak::Expand]);
    });
    rt.frame(0.0);
    let snap = rt.accessibility_tree();
    let (_, ed) = ak_node(&snap, "ed");
    assert!(ed.is_read_only());
    assert!(ed.supports_action(Ak::SetTextSelection));
    assert!(!ed.supports_action(Ak::ReplaceSelectedText));
    assert!(!ed.supports_action(Ak::SetValue));
    assert!(!ed.supports_action(Ak::Click));

    // Adding ReplaceSelectedText clears implicit read_only without advertising SetValue,
    // and the incremental tree emits the updated node.
    let _ = link.service(&mut rt, "Window");
    rt.update(|s, _| s.declared = Some(vec![Ak::ReplaceSelectedText]));
    rt.frame(0.0);
    let inc = link
        .service(&mut rt, "Window")
        .expect("incremental update on text_actions change");
    let (_, inc_ed) = ak_node(&inc, "ed");
    assert!(!inc_ed.is_read_only() && inc_ed.supports_action(Ak::ReplaceSelectedText));
    let snap = rt.accessibility_tree();
    let (_, ed) = ak_node(&snap, "ed");
    assert!(!ed.is_read_only());
    assert!(ed.supports_action(Ak::ReplaceSelectedText));
    assert!(!ed.supports_action(Ak::SetValue));
    assert!(!ed.supports_action(Ak::SetTextSelection));

    // SetValue also clears implicit read_only; explicit read_only on self/ancestor restores it
    // while preserving SetTextSelection.
    rt.update(|s, _| s.declared = Some(vec![Ak::SetTextSelection, Ak::SetValue]));
    rt.frame(0.0);
    let snap = rt.accessibility_tree();
    let (_, ed) = ak_node(&snap, "ed");
    assert!(!ed.is_read_only() && ed.supports_action(Ak::SetValue));

    for (self_ro, parent_ro) in [(true, false), (false, true)] {
        rt.update(|s, _| {
            s.read_only_self = self_ro;
            s.read_only_parent = parent_ro;
        });
        rt.frame(0.0);
        let snap = rt.accessibility_tree();
        let (_, ed) = ak_node(&snap, "ed");
        assert!(ed.is_read_only(), "self={self_ro} parent={parent_ro}");
        assert!(ed.supports_action(Ak::SetTextSelection));
        assert!(!ed.supports_action(Ak::SetValue));
        assert!(!rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value("x".into()))));
    }

    // Bound text_input keeps its native SetValue path and never invokes on_a11y_text_action.
    assert!(rt.accessibility_action("bound", Ak::SetValue, Some(ActionData::Value("new".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.bound.text, "new");
    assert_eq!(rt.state.bound_hits, 0);
    assert_eq!(rt.state.box_hits, 0);
}

#[test]
fn composes_independently_with_a11y_actions_and_on_a11y_action() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        explicit: Vec<(String, Ak)>,
        text_acts: Vec<A11yTextAction>,
        pinned: u8,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(220.0, 120.0)
            .on_a11y_action(|s: &mut State, key, action, _| {
                s.explicit.push((key.to_owned(), action));
                true
            })
            .child(
                text_input(&s.edit, style())
                    .key("ed")
                    .label("Doc")
                    .size(160.0, 28.0)
                    .a11y_actions(&[Ak::Click, Ak::Focus])
                    .a11y_action("pin", "Pin", |s: &mut State, _| s.pinned += 1)
                    .a11y_text_actions(&[Ak::SetTextSelection])
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        s.text_acts.push(act);
                        true
                    }),
            )
            .child(
                text_input(&s.edit, style())
                    .key("empty_explicit")
                    .label("EmptyExplicit")
                    .size(160.0, 28.0)
                    .a11y_actions(&[])
                    .a11y_text_actions(&[Ak::SetTextSelection])
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        s.text_acts.push(act);
                        true
                    }),
            )
            .child(
                text_input(&s.edit, style())
                    .key("no_explicit")
                    .label("NoExplicit")
                    .size(160.0, 28.0)
                    .a11y_text_actions(&[Ak::SetTextSelection])
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        s.text_acts.push(act);
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("hello"),
            ..State::default()
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (ed_id, ed) = ak_node(&tree, "ed");
    assert!(ed.supports_action(Ak::Click) && ed.supports_action(Ak::Focus));
    assert!(ed.supports_action(Ak::CustomAction) && ed.supports_action(Ak::SetTextSelection));
    assert!(!ed.supports_action(Ak::SetValue) && !ed.supports_action(Ak::ReplaceSelectedText));
    let pin_id = ed.custom_actions()[0].id;

    assert!(rt.accessibility_action("ed", Ak::Click, None));
    assert!(rt.accessibility_action("ed", Ak::Focus, None));
    assert!(rt.accessibility_action(
        "ed",
        Ak::CustomAction,
        Some(ActionData::CustomAction(pin_id))
    ));
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(ed_id, 1, ed_id, 4)));
    // Undeclared text actions must not bubble into ancestor on_a11y_action.
    assert!(!rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value("nope".into()))));
    assert!(!rt.accessibility_action(
        "no_explicit",
        Ak::SetValue,
        Some(ActionData::Value("nope".into())),
    ));
    assert!(!rt.accessibility_action(
        "no_explicit",
        Ak::ReplaceSelectedText,
        Some(ActionData::Value("nope".into())),
    ));

    let (empty_id, empty_node) = ak_node(&tree, "empty_explicit");
    assert!(!empty_node.supports_action(Ak::Click) && !empty_node.supports_action(Ak::Focus));
    assert!(empty_node.supports_action(Ak::SetTextSelection));
    assert!(rt.accessibility_action(
        "empty_explicit",
        Ak::SetTextSelection,
        sel_data(empty_id, 0, empty_id, 2),
    ));

    rt.frame(0.0);
    assert_eq!(
        rt.state.explicit,
        vec![("ed".into(), Ak::Click), ("ed".into(), Ak::Focus)]
    );
    assert_eq!(rt.state.pinned, 1);
    assert_eq!(
        rt.state.text_acts,
        vec![
            A11yTextAction::SetTextSelection {
                anchor: 1,
                focus: 4
            },
            A11yTextAction::SetTextSelection {
                anchor: 0,
                focus: 2
            },
        ]
    );
}

#[test]
fn dispatches_unicode_reversed_selection_replace_and_set_value_without_moving_focus() {
    struct State {
        edit: TextEdit,
        accept: bool,
        log: Vec<A11yTextAction>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(240.0, 100.0)
            .child(
                el().key("btn")
                    .role("button")
                    .label("Keep")
                    .size(80.0, 24.0)
                    .focusable(true),
            )
            .child(
                text_input(&s.edit, style())
                    .key("ed")
                    .label("Doc")
                    .size(180.0, 28.0)
                    .a11y_text_actions(&[
                        Ak::SetTextSelection,
                        Ak::ReplaceSelectedText,
                        Ak::SetValue,
                    ])
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        let ok = s.accept;
                        if ok {
                            s.log.push(act);
                        }
                        ok
                    }),
            )
    }

    // "aé🦀b": 'a' [0..1], 'é' [1..3], '🦀' [3..7], 'b' [7..8].
    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("aé🦀b"),
            accept: true,
            log: Vec::new(),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("btn"));

    let tree = rt.accessibility_tree();
    let (ed_id, _) = ak_node(&tree, "ed");
    let run_id = first_run_id(&tree, "ed");

    // Reversed selection over "é🦀" via TextRun char indices (3 -> 1) => UTF-8 bytes (7 -> 1).
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(run_id, 3, run_id, 1)));
    // Reversed selection directly on the field node in UTF-8 bytes.
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(ed_id, 8, ed_id, 3)));
    assert!(rt.accessibility_action(
        "ed",
        Ak::ReplaceSelectedText,
        Some(ActionData::Value("ok".into())),
    ));
    assert!(rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value("whole".into()))));
    // Mismatched ActionData variants are rejected.
    assert!(!rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::NumericValue(1.0))));
    assert!(!rt.accessibility_action("ed", Ak::ReplaceSelectedText, None));
    assert!(!rt.accessibility_action("ed", Ak::SetTextSelection, None));

    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        vec![
            A11yTextAction::SetTextSelection {
                anchor: 7,
                focus: 1
            },
            A11yTextAction::SetTextSelection {
                anchor: 8,
                focus: 3
            },
            A11yTextAction::ReplaceSelectedText { text: "ok".into() },
            A11yTextAction::SetValue {
                value: "whole".into()
            },
        ]
    );
    assert_eq!(rt.presented_focus_key(), Some("btn"));
    assert_eq!(rt.state.edit.text, "aé🦀b");

    // Declining an action returns false cleanly without recording or moving focus.
    rt.update(|s, _| s.accept = false);
    rt.frame(0.0);
    assert!(rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value("drop".into()))));
    rt.frame(0.0);
    assert_eq!(rt.state.log.len(), 4);
    assert_eq!(rt.presented_focus_key(), Some("btn"));

    // Queued Debug formatting redacts delegated edit strings.
    let nid = split_id(ed_id).0;
    let dbg = format!(
        "{:?}",
        A11yAct::DelegateText(Box::new(DelegateTextAct {
            node_id: nid,
            text_hash: None,
            payload: DelegateTextPayload::SetValue(rune_core::zeroize::Zeroizing::new(
                "top-secret".into(),
            )),
        }))
    );
    assert!(dbg.contains("[redacted]") && !dbg.contains("top-secret"));
}

#[test]
fn rejects_invalid_utf8_out_of_bounds_and_stale_requests() {
    struct State {
        edit: TextEdit,
        allow_set_value: bool,
        log: Vec<A11yTextAction>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let acts: &[Ak] = if s.allow_set_value {
            &[Ak::SetTextSelection, Ak::SetValue]
        } else {
            &[Ak::SetTextSelection]
        };
        col()
            .child(
                el().key("other")
                    .role("button")
                    .label("Other")
                    .size(40.0, 20.0),
            )
            .child(
                text_input(&s.edit, style())
                    .key("ed")
                    .label("Doc")
                    .size(180.0, 28.0)
                    .a11y_text_actions(acts)
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        s.log.push(act);
                        true
                    }),
            )
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("aé🦀b"),
            allow_set_value: true,
            log: Vec::new(),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (ed_id, _) = ak_node(&tree, "ed");
    let (other_id, _) = ak_node(&tree, "other");
    let run_id = first_run_id(&tree, "ed");

    // Mid-UTF-8 and out-of-bounds byte offsets on the field node are rejected, never clamped.
    for (a, b) in [(2, 7), (0, 4), (5, 6), (0, 9), (9, 0), (usize::MAX, 0)] {
        assert!(
            !rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(ed_id, a, ed_id, b)),
            "({a}, {b})"
        );
    }
    // Out-of-bounds TextRun char index (5 > 4 chars), mixed field/run, and foreign node fail.
    assert!(!rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(run_id, 0, run_id, 5)));
    assert!(!rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(ed_id, 0, run_id, 1)));
    assert!(!rt.accessibility_action(
        "ed",
        Ak::SetTextSelection,
        sel_data(other_id, 0, other_id, 0)
    ));

    // Exact ends are valid.
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(ed_id, 0, ed_id, 8)));
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(run_id, 4, run_id, 4)));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        vec![
            A11yTextAction::SetTextSelection {
                anchor: 0,
                focus: 8
            },
            A11yTextAction::SetTextSelection {
                anchor: 8,
                focus: 8
            },
        ]
    );

    // Deactivation and same-turn reactivation drop queued delegated text actions.
    let sel_req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: ed_id,
        data: sel_data(ed_id, 0, ed_id, 1),
    };
    let mut link = AccessibilityLink::new();
    for (in_runtime, reactivate) in [(false, true), (true, false), (true, true)] {
        link.activate();
        assert!(link.service(&mut rt, "Window").is_some());
        Actions(link.shared.clone()).do_action(sel_req.clone());
        if in_runtime {
            assert!(link.receive_core(rt.core_mut(), "Window"));
        }
        Deactivation(link.shared.clone()).deactivate_accessibility();
        if reactivate {
            link.activate();
            assert!(
                Activation(link.shared.clone())
                    .request_initial_tree()
                    .is_none()
            );
        }
        assert!(!link.receive_core(rt.core_mut(), "Window"));
        rt.frame(0.0);
        assert_eq!(
            rt.state.log.len(),
            2,
            "in_runtime={in_runtime} reactivate={reactivate}"
        );
    }

    // Drain-time revalidation rejects stale text hashes, shrunk/mid-UTF-8 offsets, and dropped actions.
    let nid = split_id(ed_id).0;
    rt.update(|s, _| {
        s.edit = TextEdit::new("é");
        s.allow_set_value = false;
    });
    rt.frame(0.0);
    let (core, mut app) = rt.split_mut();
    let path = core
        .tree
        .nodes
        .iter()
        .find(|n| n.id == nid)
        .unwrap()
        .path
        .to_string();
    let stale_cases = [
        DelegateTextAct {
            node_id: nid,
            text_hash: Some(0xdead_beef),
            payload: DelegateTextPayload::SetTextSelection {
                anchor: 0,
                focus: 2,
            },
        },
        DelegateTextAct {
            node_id: nid,
            text_hash: None,
            payload: DelegateTextPayload::SetTextSelection {
                anchor: 0,
                focus: 1,
            },
        },
        DelegateTextAct {
            node_id: nid,
            text_hash: None,
            payload: DelegateTextPayload::SetTextSelection {
                anchor: 0,
                focus: 8,
            },
        },
        DelegateTextAct {
            node_id: rune_motion::NodeId(nid.0.wrapping_add(999)),
            text_hash: None,
            payload: DelegateTextPayload::SetTextSelection {
                anchor: 0,
                focus: 0,
            },
        },
        DelegateTextAct {
            node_id: nid,
            text_hash: None,
            payload: DelegateTextPayload::SetValue(rune_core::zeroize::Zeroizing::new("x".into())),
        },
    ];
    for act in stale_cases {
        assert!(!core.run_a11y(
            &mut app,
            path.clone(),
            A11yAct::DelegateText(Box::new(act)),
            &mut Tx::default(),
        ));
    }

    // Empty text rejects unfenced selection while full sync is pending, then allows only (0, 0).
    rt.update(|s, _| s.edit = TextEdit::new(""));
    rt.frame(0.0);
    let empty_id = ak_node(&rt.accessibility_tree(), "ed").0;
    assert!(!rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(empty_id, 0, empty_id, 0)));
    let snap = link.service(&mut rt, "Window").expect("publish empty");
    let (empty_id, _) = ak_node(&snap, "ed");
    assert!(rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(empty_id, 0, empty_id, 0)));
    assert!(!rt.accessibility_action("ed", Ak::SetTextSelection, sel_data(empty_id, 0, empty_id, 1)));
}

#[test]
fn secure_disabled_inert_and_modal_safeguards() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        disabled: bool,
        inert_parent: bool,
        modal: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let ed = text_input(&s.edit, style())
            .key("ed")
            .label("Doc")
            .size(160.0, 28.0)
            .a11y_text_actions(&[Ak::SetTextSelection, Ak::ReplaceSelectedText, Ak::SetValue])
            .on_a11y_text_action(|_: &mut State, _, _| true);
        let sec = text_input(&s.edit, style())
            .key("sec")
            .label("Secret")
            .size(160.0, 28.0)
            .secure()
            .a11y_text_actions(&[Ak::SetTextSelection, Ak::ReplaceSelectedText, Ak::SetValue])
            .on_a11y_text_action(|_: &mut State, _, _| true);
        let mut wrap = col().child(ed).child(sec);
        if s.disabled {
            wrap = wrap.disabled(true);
        }
        if s.inert_parent {
            wrap = wrap.inert();
        }
        let root = col().child(wrap);
        if s.modal {
            root.child(
                el().key("modal")
                    .role("dialog")
                    .size(80.0, 40.0)
                    .modal_trap(),
            )
        } else {
            root
        }
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("hunter2"),
            ..State::default()
        },
        view,
        (240.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (ed_id, _) = ak_node(&tree, "ed");
    let (sec_id, sec) = ak_node(&tree, "sec");
    assert!(sec.value().is_none());
    assert!(!sec.supports_action(Ak::SetTextSelection));
    assert!(!rt.accessibility_action("sec", Ak::SetTextSelection, sel_data(sec_id, 0, sec_id, 2)));
    assert!(sec.supports_action(Ak::SetValue) && sec.supports_action(Ak::ReplaceSelectedText));

    let sel_req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: ed_id,
        data: sel_data(ed_id, 0, ed_id, 2),
    };
    let val_req = ActionRequest {
        action: Ak::SetValue,
        target_tree: TreeId::ROOT,
        target_node: ed_id,
        data: Some(ActionData::Value("x".into())),
    };
    for (disabled, inert_parent, modal) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        rt.update(|s, _| {
            s.disabled = disabled;
            s.inert_parent = inert_parent;
            s.modal = modal;
        });
        rt.frame(0.0);
        assert!(
            !rt.a11y_action(&sel_req),
            "sel blocked for ({disabled}, {inert_parent}, {modal})"
        );
        assert!(
            !rt.a11y_action(&val_req),
            "val blocked for ({disabled}, {inert_parent}, {modal})"
        );
    }
}

#[test]
fn pointer_cursor_passthrough_and_web_value_dispatch() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        mode: u8,
        child_pressable: bool,
        focusable: bool,
        parent_presses: u8,
        child_presses: u8,
        values: Vec<String>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut ed = text_input(&s.edit, style())
            .key("ed")
            .label("Doc")
            .size(180.0, 40.0);
        match s.mode {
            1 => {
                ed = ed
                    .a11y_text_actions(&[Ak::SetTextSelection, Ak::SetValue])
                    .on_a11y_text_action(|s: &mut State, act, _| {
                        if let A11yTextAction::SetValue { value } = act {
                            s.values.push(value);
                        }
                        true
                    });
            }
            2 => {
                ed = ed.a11y_text_actions(&[]);
            }
            _ => {}
        }
        if s.child_pressable {
            ed = ed.on_press(|s: &mut State| s.child_presses += 1);
        }
        if s.focusable {
            ed = ed.focusable(true);
        }
        col()
            .size(180.0, 40.0)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State| s.parent_presses += 1)
            .child(ed)
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("hello"),
            ..State::default()
        },
        view,
        (220.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (x, y) = rt.find("ed").expect("ed center");

    // Plain unbound text_input still captures text cursor and clicks.
    rt.pointer_move(x, y);
    assert_eq!(rt.cursor(), Cursor::Text);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.parent_presses, 0);

    // Delegated provider skips hit-testing and cursor capture when it has no explicit handlers.
    for mode in [1u8, 2u8] {
        rt.update(|s, _| s.mode = mode);
        rt.frame(0.0);
        rt.pointer_move(x, y);
        assert_eq!(rt.cursor(), Cursor::Pointer, "mode={mode}");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.parent_presses, mode, "mode={mode}");
    }

    // Explicit on_press on the provider opts back into receiving clicks.
    rt.update(|s, _| {
        s.mode = 1;
        s.child_pressable = true;
    });
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.child_presses, 1);

    // Web mirror a11y_value routes to delegated SetValue without a11y_press stealing focus.
    let path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("ed"))
        .unwrap()
        .path
        .to_string();
    assert!(
        rt.web_a11y_action(&json!({ "kind": "a11y_value", "path": &path, "text": "from-web" }))
    );
    rt.frame(0.0);
    assert_eq!(rt.state.values, vec!["from-web"]);

    rt.update(|s, _| {
        s.child_pressable = false;
        s.focusable = false;
    });
    rt.frame(0.0);
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_press", "path": &path })));
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), None);

    rt.update(|s, _| s.focusable = true);
    rt.frame(0.0);
    press_key(&mut rt, Key::Tab);
    assert_eq!(rt.presented_focus_key(), Some("ed"));
}
struct EdState {
    edit: TextEdit,
    acts: &'static [Ak],
    log: Vec<A11yTextAction>,
}

fn ed_view(s: &EdState, _: &mut Cx<EdState>) -> El {
    text_input(&s.edit, style())
        .key("ed")
        .label("Doc")
        .size(160.0, 28.0)
        .a11y_text_actions(s.acts)
        .on_a11y_text_action(|s: &mut EdState, act, _| {
            s.log.push(act);
            true
        })
}

fn opt_ed_view(s: &EdState, cx: &mut Cx<EdState>) -> El {
    let c = col().size(160.0, 40.0);
    if s.acts.is_empty() { c } else { c.child(ed_view(s, cx)) }
}

fn key_path<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().path.to_string()
}

fn drain_del<S: 'static>(rt: &mut Runtime<S>, path: &str, nid: rune_motion::NodeId, payload: DelegateTextPayload) -> bool {
    let (core, mut app) = rt.split_mut();
    core.run_a11y(&mut app, path.to_owned(), A11yAct::DelegateText(Box::new(DelegateTextAct { node_id: nid, text_hash: None, payload })), &mut Tx::default())
}

#[test]
fn rejects_oversized_payloads_and_stale_published_selections() {
    // Oversized payloads (> MAX_DELEGATED_TEXT_BYTES) fail on native and web; exact cap succeeds.
    let mut rt = Runtime::new(
        EdState { edit: TextEdit::new("abcd"), acts: &[Ak::SetTextSelection, Ak::ReplaceSelectedText, Ak::SetValue], log: Vec::new() },
        ed_view, (200.0, 60.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let path = key_path(&rt, "ed");
    let over = "x".repeat(MAX_DELEGATED_TEXT_BYTES + 1);
    assert!(!rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value(over.as_str().into()))));
    assert!(!rt.accessibility_action("ed", Ak::ReplaceSelectedText, Some(ActionData::Value(over.as_str().into()))));
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_value", "path": &path, "text": over.as_str() })));
    let exact = "a".repeat(MAX_DELEGATED_TEXT_BYTES);
    assert!(rt.accessibility_action("ed", Ak::SetValue, Some(ActionData::Value(exact.as_str().into()))));
    assert!(rt.web_a11y_action(&json!({ "kind": "a11y_value", "path": &path, "text": exact.as_str() })));
    rt.frame(0.0);
    assert_eq!(rt.state.log.len(), 2);
    rt.state.log.clear();

    // Stale SetTextSelection after publishing "abcd" and drifting live text to "wxyz".
    let pre_id = ak_node(&rt.accessibility_tree(), "ed").0;
    let sel_req = |node| ActionRequest { action: Ak::SetTextSelection, target_tree: TreeId::ROOT, target_node: pre_id, data: sel_data(node, 1, node, 3) };
    rt.a11y_activate("Win");
    assert!(!rt.a11y_action(&sel_req(pre_id)));
    assert!(!drain_del(&mut rt, &path, split_id(pre_id).0, DelegateTextPayload::SetTextSelection { anchor: 1, focus: 3 }));
    let snap = rt.a11y_update().expect("r1");
    let r1 = rt.a11y_revision();
    let (ed_id, _) = ak_node(&snap, "ed");
    assert_eq!(ed_id, pre_id);
    let run_id = first_run_id(&snap, "ed");
    assert_eq!(rt.a11y_action_fenced(&sel_req(ed_id), SemanticActionFence::Generation(r1)), Ok(()));
    rt.frame(0.0);
    assert_eq!(rt.state.log.len(), 1);
    rt.update(|s, _| s.edit = TextEdit::new("wxyz"));
    rt.frame(0.0);
    for t in [ed_id, run_id] {
        assert!(!rt.a11y_action(&sel_req(t)));
        assert!(rt.a11y_action_fenced(&sel_req(t), SemanticActionFence::Generation(r1)).is_err());
    }
    assert!(!drain_del(&mut rt, &path, split_id(ed_id).0, DelegateTextPayload::SetTextSelection { anchor: 1, focus: 3 }));
    assert!(rt.a11y_update().is_some());
    let r2 = rt.a11y_revision();
    assert_eq!(rt.a11y_action_fenced(&sel_req(ed_id), SemanticActionFence::Generation(r1)), Err(SemanticActionRejection::StaleRevision { requested: r1, current: r2 }));
    assert_eq!(rt.a11y_action_fenced(&sel_req(ed_id), SemanticActionFence::Generation(r2)), Ok(()));
    rt.frame(0.0);
    assert_eq!(rt.state.log.len(), 2);

    // Newly mounted unpublished target on a published active tree fails unfenced intake and drain.
    let mut rt2 = Runtime::new(EdState { edit: TextEdit::new("ab"), acts: &[], log: Vec::new() }, opt_ed_view, (160.0, 40.0), Env::new(true, 1.0));
    rt2.frame(0.0); rt2.a11y_activate("Win"); assert!(rt2.a11y_update().is_some());
    rt2.update(|s, _| s.acts = &[Ak::SetTextSelection]); rt2.frame(0.0);
    let (np, pid2) = (key_path(&rt2, "ed"), ak_node(&rt2.accessibility_tree(), "ed").0);
    assert!(!rt2.a11y_action(&ActionRequest { action: Ak::SetTextSelection, target_tree: TreeId::ROOT, target_node: pid2, data: sel_data(pid2, 0, pid2, 1) }));
    assert!(!drain_del(&mut rt2, &np, split_id(pid2).0, DelegateTextPayload::SetTextSelection { anchor: 0, focus: 1 }));
    assert!(rt2.a11y_update().is_some());
    assert!(rt2.accessibility_action("ed", Ak::SetTextSelection, sel_data(pid2, 0, pid2, 1)));
    rt2.frame(0.0); assert_eq!(rt2.state.log.len(), 1);
}

#[test]
fn rejects_delegated_text_actions_in_secure_owned_portal() {
    const POP: OverlayTarget = OverlayTarget::new("pop");
    fn view(s: &EdState, cx: &mut Cx<EdState>) -> El {
        col()
            .size(240.0, 100.0)
            .child(col().key("vault").secure().portal(POP, col().key("sp").child(ed_view(s, cx))))
            .child(el().key("host").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).overlay_target(POP))
    }
    let mut rt = Runtime::new(
        EdState { edit: TextEdit::new("secret"), acts: &[Ak::SetTextSelection, Ak::ReplaceSelectedText, Ak::SetValue], log: Vec::new() },
        view, (240.0, 100.0), Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let ppath = key_path(&rt, "ed");
    assert!(rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some("sp") && n.in_secure() && !n.is_secure()));
    let (idx, node) = rt.core().tree.nodes.iter().enumerate().find(|(_, n)| n.key.as_deref() == Some("ed")).unwrap();
    // `prepare_text` sets `text.redacted` on inherited-secure inputs for cache isolation, so `is_secure()` is true while `a11y.secure` stays false.
    assert!(node.in_secure() && !node.a11y.secure && node.input.as_deref().is_some_and(|i| !i.edit.is_secure()) && node.text().is_some_and(|t| t.redacted));
    let (nid, pid) = (node.id, element_id(node.id));
    assert!(rt.core().mirror_aria(idx).read_only());
    let snap = rt.accessibility_tree();
    if let Some((_, ak)) = snap.nodes.iter().find(|(_, n)| n.author_id() == Some("ed")) {
        assert!(ak.is_read_only() && !ak.supports_action(Ak::SetTextSelection) && !ak.supports_action(Ak::ReplaceSelectedText) && !ak.supports_action(Ak::SetValue));
    }
    for (action, data) in [
        (Ak::SetTextSelection, sel_data(pid, 0, pid, 2)),
        (Ak::ReplaceSelectedText, Some(ActionData::Value("x".into()))),
        (Ak::SetValue, Some(ActionData::Value("x".into()))),
    ] {
        assert!(!rt.a11y_action(&ActionRequest { action, target_tree: TreeId::ROOT, target_node: pid, data }));
    }
    assert!(!rt.web_a11y_action(&json!({ "kind": "a11y_value", "path": &ppath, "text": "x" })));
    for payload in [
        DelegateTextPayload::SetTextSelection { anchor: 0, focus: 2 },
        DelegateTextPayload::ReplaceSelectedText(rune_core::zeroize::Zeroizing::new("x".into())),
        DelegateTextPayload::SetValue(rune_core::zeroize::Zeroizing::new("x".into())),
    ] {
        assert!(!drain_del(&mut rt, &ppath, nid, payload));
    }
    assert!(rt.state.log.is_empty());
}
