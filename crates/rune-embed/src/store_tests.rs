use std::sync::{Arc, Mutex};

use crate::events::EventQueue;
use crate::{
    ClipMode, ColorSpec, EmbedEvent, Limits, NodeId, NodeKind, NodeProps, Patch, PatchError,
    PropChange, PropsPatch, TreeOp, TreeSpec, TreeStore,
};

fn n(id: u32) -> NodeId {
    NodeId(id)
}

fn text_props(s: &str) -> NodeProps {
    NodeProps {
        text: Some(s.to_owned()),
        ..NodeProps::default()
    }
}

fn input_props(val: &str) -> NodeProps {
    NodeProps {
        value: Some(val.to_owned()),
        on_input: true,
        single_line: true,
        ..NodeProps::default()
    }
}

#[test]
fn create_attach_move_detach_and_remove_maintain_tree_invariants() {
    let mut store = TreeStore::default();
    assert!(store.is_empty());
    assert_eq!(store.root(), None);

    let patch = Patch::new()
        .push(TreeOp::Create {
            id: n(1),
            kind: NodeKind::Col,
            key: Some("root".into()),
            props: NodeProps::default(),
        })
        .push(TreeOp::SetRoot { id: Some(n(1)) })
        .push(TreeOp::Create {
            id: n(2),
            kind: NodeKind::Text,
            key: Some("a".into()),
            props: text_props("A"),
        })
        .push(TreeOp::Create {
            id: n(3),
            kind: NodeKind::Text,
            key: Some("b".into()),
            props: text_props("B"),
        })
        .push(TreeOp::Create {
            id: n(4),
            kind: NodeKind::Text,
            key: Some("c".into()),
            props: text_props("C"),
        })
        .push(TreeOp::SetChildren {
            parent: n(1),
            children: vec![n(2), n(3), n(4)],
        });

    assert!(store.apply_patch(&patch).unwrap());
    assert_eq!(store.len(), 4);
    assert_eq!(store.root(), Some(n(1)));
    assert_eq!(store.children_of(n(1)), Some(&[n(2), n(3), n(4)][..]));
    assert_eq!(store.parent_of(n(3)), Some(n(1)));

    // Move c (index 2) to index 0.
    assert!(
        store
            .apply_op(&TreeOp::MoveChild {
                parent: n(1),
                child: n(4),
                index: 0,
            })
            .unwrap()
    );
    assert_eq!(store.children_of(n(1)), Some(&[n(4), n(2), n(3)][..]));

    // Moving to the same index is a no-op.
    assert!(
        !store
            .apply_op(&TreeOp::MoveChild {
                parent: n(1),
                child: n(4),
                index: 0,
            })
            .unwrap()
    );

    // Detach keeps node allocated so it can be reinserted.
    assert!(
        store
            .apply_op(&TreeOp::RemoveChild {
                parent: n(1),
                child: n(2),
            })
            .unwrap()
    );
    assert!(store.contains(n(2)));
    assert_eq!(store.parent_of(n(2)), None);
    assert_eq!(store.children_of(n(1)), Some(&[n(4), n(3)][..]));

    // Reinsert at index 1.
    assert!(
        store
            .apply_op(&TreeOp::InsertChild {
                parent: n(1),
                child: n(2),
                index: Some(1),
            })
            .unwrap()
    );
    assert_eq!(store.children_of(n(1)), Some(&[n(4), n(2), n(3)][..]));

    // Non-recursive remove leaves children detached.
    assert!(
        store
            .apply_op(&TreeOp::Remove {
                id: n(1),
                recursive: false,
            })
            .unwrap()
    );
    assert_eq!(store.root(), None);
    assert!(!store.contains(n(1)));
    assert_eq!(store.len(), 3);
    assert_eq!(store.parent_of(n(2)), None);
}

#[test]
fn recursive_remove_drops_entire_subtree_and_inputs() {
    let mut store = TreeStore::default();
    let tree = TreeSpec::new(n(1), NodeKind::Col).child(
        TreeSpec::new(n(2), NodeKind::Row)
            .child(TreeSpec::new(n(3), NodeKind::Text).props(text_props("hi")))
            .child(TreeSpec::new(n(4), NodeKind::TextInput).props(input_props("draft"))),
    );
    store.replace_tree(tree).unwrap();
    assert_eq!(store.input_descendants(n(1)), Some(1));
    assert_eq!(store.input_descendants(n(2)), Some(1));
    assert_eq!(store.input_value(n(4)), Some("draft"));

    store
        .apply_op(&TreeOp::Remove {
            id: n(2),
            recursive: true,
        })
        .unwrap();
    assert_eq!(store.len(), 1);
    assert_eq!(store.input_descendants(n(1)), Some(0));
    assert_eq!(store.input_value(n(4)), None);
    assert!(!store.contains(n(3)));
}

#[test]
fn subtree_version_bumps_only_changed_node_and_ancestors() {
    let mut store = TreeStore::default();
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .child(
            TreeSpec::new(n(2), NodeKind::Row)
                .child(TreeSpec::new(n(3), NodeKind::Text).props(text_props("left"))),
        )
        .child(
            TreeSpec::new(n(4), NodeKind::Row)
                .child(TreeSpec::new(n(5), NodeKind::Text).props(text_props("right"))),
        );
    store.replace_tree(tree).unwrap();

    let v_root = store.subtree_version(n(1)).unwrap();
    let v_left = store.subtree_version(n(2)).unwrap();
    let v_right = store.subtree_version(n(4)).unwrap();
    let v_right_leaf = store.subtree_version(n(5)).unwrap();

    assert!(
        store
            .apply_op(&TreeOp::SetText {
                id: n(3),
                text: "left-updated".into(),
            })
            .unwrap()
    );

    assert!(store.subtree_version(n(1)).unwrap() > v_root);
    assert!(store.subtree_version(n(2)).unwrap() > v_left);
    assert_eq!(store.subtree_version(n(4)).unwrap(), v_right);
    assert_eq!(store.subtree_version(n(5)).unwrap(), v_right_leaf);

    // Setting the exact same text is a no-op with zero version bump.
    let v_after = store.subtree_version(n(1)).unwrap();
    assert!(
        !store
            .apply_op(&TreeOp::SetText {
                id: n(3),
                text: "left-updated".into(),
            })
            .unwrap()
    );
    assert_eq!(store.subtree_version(n(1)).unwrap(), v_after);
}

#[test]
fn revision_stays_monotonic_across_clear_and_id_reuse() {
    let mut store = TreeStore::default();
    store
        .apply_op(&TreeOp::Create {
            id: n(1),
            kind: NodeKind::Text,
            key: None,
            props: text_props("v1"),
        })
        .unwrap();
    let first_v = store.subtree_version(n(1)).unwrap();

    store.apply_op(&TreeOp::Clear).unwrap();
    store
        .apply_op(&TreeOp::Create {
            id: n(1),
            kind: NodeKind::Text,
            key: None,
            props: text_props("v2"),
        })
        .unwrap();
    assert!(store.subtree_version(n(1)).unwrap() > first_v);
}

#[test]
fn set_children_lifting_grandchild_input_keeps_exact_counts() {
    for order in [[n(2), n(3)], [n(3), n(2)]] {
        let mut store = TreeStore::default();
        let tree = TreeSpec::new(n(1), NodeKind::Col).child(
            TreeSpec::new(n(2), NodeKind::Row)
                .child(TreeSpec::new(n(3), NodeKind::TextInput).props(input_props("x"))),
        );
        store.replace_tree(tree).unwrap();
        assert_eq!(store.input_descendants(n(1)), Some(1));
        assert_eq!(store.input_descendants(n(2)), Some(1));
        assert_eq!(store.input_descendants(n(3)), Some(1));

        store
            .apply_op(&TreeOp::SetChildren {
                parent: n(1),
                children: order.to_vec(),
            })
            .unwrap();
        assert_eq!(store.children_of(n(1)), Some(&order[..]));
        assert_eq!(store.children_of(n(2)), Some(&[][..]));
        assert_eq!(store.input_descendants(n(1)), Some(1));
        assert_eq!(store.input_descendants(n(2)), Some(0));
        assert_eq!(store.input_descendants(n(3)), Some(1));
        assert_eq!(store.parent_of(n(3)), Some(n(1)));
    }
}

#[test]
fn rejects_cycles_duplicates_leaf_children_and_invalid_colors() {
    let mut store = TreeStore::default();
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .child(TreeSpec::new(n(2), NodeKind::Row))
        .child(TreeSpec::new(n(3), NodeKind::Text).props(text_props("leaf")));
    store.replace_tree(tree).unwrap();

    // Self cycle.
    assert_eq!(
        store.apply_op(&TreeOp::InsertChild {
            parent: n(1),
            child: n(1),
            index: None,
        }),
        Err(PatchError::CycleDetected {
            parent: n(1),
            child: n(1),
        })
    );

    // Ancestor cycle.
    assert_eq!(
        store.apply_op(&TreeOp::InsertChild {
            parent: n(2),
            child: n(1),
            index: None,
        }),
        Err(PatchError::CycleDetected {
            parent: n(2),
            child: n(1),
        })
    );

    // Duplicate child in SetChildren.
    assert_eq!(
        store.apply_op(&TreeOp::SetChildren {
            parent: n(1),
            children: vec![n(2), n(2)],
        }),
        Err(PatchError::DuplicateChild {
            parent: n(1),
            child: n(2),
        })
    );

    // Children on leaf node.
    assert_eq!(
        store.apply_op(&TreeOp::InsertChild {
            parent: n(3),
            child: n(2),
            index: None,
        }),
        Err(PatchError::NotAContainer(n(3)))
    );

    // Wrong kind for SetText / SetValue.
    assert_eq!(
        store.apply_op(&TreeOp::SetText {
            id: n(2),
            text: "nope".into(),
        }),
        Err(PatchError::NotText(n(2)))
    );
    assert_eq!(
        store.apply_op(&TreeOp::SetValue {
            id: n(3),
            value: "nope".into(),
            ack_seq: None,
            selection: None,
        }),
        Err(PatchError::NotTextInput(n(3)))
    );

    // Invalid hex color rejected before mutating existing props.
    let err = store.apply_op(&TreeOp::PatchProps {
        id: n(2),
        patch: PropsPatch {
            fill: PropChange::Set(ColorSpec::Hex("not-a-color".into())),
            w: PropChange::Set(999.0),
            ..PropsPatch::default()
        },
    });
    assert!(matches!(err, Err(PatchError::InvalidColor(_))));
    assert_eq!(store.props_of(n(2)).unwrap().w, None);

    // Non-finite srgba rejected.
    let err = ColorSpec::Srgba([1.0, f32::NAN, 0.0, 1.0]).to_color();
    assert!(matches!(err, Err(PatchError::InvalidColor(_))));

    // Failed replace_tree leaves previous tree untouched.
    let bad = TreeSpec::new(n(10), NodeKind::Col).child(TreeSpec::new(n(10), NodeKind::Box));
    assert_eq!(
        store.replace_tree(bad),
        Err(PatchError::DuplicateNode(n(10)))
    );
    assert_eq!(store.root(), Some(n(1)));
    assert_eq!(store.len(), 3);
}

#[test]
fn enforces_limits_and_sanitizes_non_finite_floats() {
    let limits = Limits {
        max_nodes: 3,
        max_depth: 1,
        max_ops_per_patch: 2,
        max_children_per_node: 2,
        max_events_queued: 4,
        max_string_bytes: 5,
    };
    let mut store = TreeStore::new(limits);

    // Too many ops in one patch.
    let too_many = Patch {
        ops: vec![TreeOp::Blur, TreeOp::Blur, TreeOp::Blur],
    };
    assert_eq!(
        store.apply_patch(&too_many),
        Err(PatchError::LimitExceeded {
            what: "patch ops",
            limit: 2,
        })
    );

    // Oversized string rejected.
    assert_eq!(
        store.apply_op(&TreeOp::Create {
            id: n(1),
            kind: NodeKind::Text,
            key: None,
            props: text_props("123456"),
        }),
        Err(PatchError::LimitExceeded {
            what: "text",
            limit: 5,
        })
    );

    // Depth limit rejected.
    let deep = TreeSpec::new(n(1), NodeKind::Col)
        .child(TreeSpec::new(n(2), NodeKind::Col).child(TreeSpec::new(n(3), NodeKind::Box)));
    assert_eq!(
        store.replace_tree(deep),
        Err(PatchError::LimitExceeded {
            what: "tree depth",
            limit: 1,
        })
    );

    // Non-finite floats sanitized cleanly and opacity clamped.
    let ok = TreeSpec::new(n(1), NodeKind::Box).props(NodeProps {
        w: Some(f32::NAN),
        h: Some(f32::INFINITY),
        opacity: Some(2.5),
        clip: Some(ClipMode::Rounded { radius: -4.0 }),
        ..NodeProps::default()
    });
    store.replace_tree(ok).unwrap();
    let p = store.props_of(n(1)).unwrap();
    assert_eq!(p.w, None);
    assert_eq!(p.h, None);
    assert_eq!(p.opacity, Some(1.0));
    assert_eq!(p.clip, Some(ClipMode::Rounded { radius: 0.0 }));
}

#[test]
fn seq_fencing_and_utf8_selection_clamping() {
    let mut store = TreeStore::default();
    store
        .replace_tree(TreeSpec::new(n(1), NodeKind::TextInput).props(input_props("hi")))
        .unwrap();
    assert_eq!(store.input_seq(n(1)), Some(0));

    // Simulate two user edits inside Rune: "hi" -> "hi🦀" (seq 1) -> "hi🦀!" (seq 2).
    store.input_edit_mut(n(1)).unwrap().replace_text("hi🦀");
    let (_, _, seq1, _, _, _) = store.record_input_change(n(1)).unwrap();
    assert_eq!(seq1, 1);
    store.input_edit_mut(n(1)).unwrap().replace_text("hi🦀!");
    let (_, _, seq2, _, _, _) = store.record_input_change(n(1)).unwrap();
    assert_eq!(seq2, 2);

    // Stale SetValue echo (ack_seq = 1 < 2) must be ignored as a no-op.
    assert!(
        !store
            .apply_op(&TreeOp::SetValue {
                id: n(1),
                value: "hi🦀".into(),
                ack_seq: Some(1),
                selection: None,
            })
            .unwrap()
    );
    assert_eq!(store.input_value(n(1)), Some("hi🦀!"));

    // Stale PatchProps echo is also a no-op.
    assert!(
        !store
            .apply_op(&TreeOp::PatchProps {
                id: n(1),
                patch: PropsPatch {
                    value: PropChange::Set("hi🦀".into()),
                    ack_seq: PropChange::Set(1),
                    ..PropsPatch::default()
                },
            })
            .unwrap()
    );
    assert_eq!(store.input_value(n(1)), Some("hi🦀!"));

    // Matching ack_seq with identical text is a no-op.
    assert!(
        !store
            .apply_op(&TreeOp::SetValue {
                id: n(1),
                value: "hi🦀!".into(),
                ack_seq: Some(2),
                selection: None,
            })
            .unwrap()
    );

    // Unconditional server rewrite with mid-codepoint selection clamps safely inside UTF-8.
    assert!(
        store
            .apply_op(&TreeOp::SetValue {
                id: n(1),
                value: "a🦀b".into(),
                ack_seq: None,
                selection: Some([2, 99]),
            })
            .unwrap()
    );
    let edit = &store.input(n(1)).unwrap().edit;
    assert_eq!(edit.text, "a🦀b");
    assert!(edit.text.is_char_boundary(edit.anchor));
    assert!(edit.text.is_char_boundary(edit.focus));
    assert_eq!(edit.focus, edit.text.len());

    // replace_tree preserves seq & ignores stale echo for surviving TextInput id.
    let stale_tree = TreeSpec::new(n(1), NodeKind::TextInput).props(NodeProps {
        value: Some("old".into()),
        ack_seq: Some(1),
        ..NodeProps::default()
    });
    store.replace_tree(stale_tree).unwrap();
    assert_eq!(store.input_seq(n(1)), Some(2));
    assert_eq!(store.input_value(n(1)), Some("a🦀b"));
}

#[test]
fn event_queue_caps_buffer_and_avoids_reentrant_deadlock() {
    let q = Arc::new(EventQueue::new(2));
    q.push(EmbedEvent::Press {
        id: n(1),
        key: None,
    });
    q.push(EmbedEvent::Press {
        id: n(2),
        key: None,
    });
    q.push(EmbedEvent::Press {
        id: n(3),
        key: None,
    });
    assert_eq!(q.dropped(), 1);
    assert_eq!(
        q.drain(),
        vec![
            EmbedEvent::Press {
                id: n(2),
                key: None
            },
            EmbedEvent::Press {
                id: n(3),
                key: None
            },
        ]
    );

    // Re-entrant emit inside callback buffers instead of deadlocking.
    let q_clone = Arc::clone(&q);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    q.set_callback(move |ev| {
        seen_clone.lock().unwrap().push(ev.clone());
        if matches!(ev, EmbedEvent::Press { id: NodeId(10), .. }) {
            q_clone.push(EmbedEvent::Press {
                id: n(11),
                key: Some("nested".into()),
            });
        }
    });
    q.push(EmbedEvent::Press {
        id: n(10),
        key: Some("outer".into()),
    });
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(
        q.drain(),
        vec![EmbedEvent::Press {
            id: n(11),
            key: Some("nested".into()),
        }]
    );
}

#[cfg(feature = "json")]
#[test]
fn props_patch_json_distinguishes_omitted_null_and_value() {
    let raw = r##"{"w":120.0,"h":null,"fill":"#ff0000"}"##;
    let patch: PropsPatch = crate::json::from_str(raw).unwrap();
    assert_eq!(patch.w, PropChange::Set(120.0));
    assert_eq!(patch.h, PropChange::Clear);
    assert_eq!(patch.gap, PropChange::Keep);
    assert_eq!(
        patch.fill,
        PropChange::Set(ColorSpec::Hex("#ff0000".into()))
    );

    let round = crate::json::to_string(&patch).unwrap();
    let again: PropsPatch = crate::json::from_str(&round).unwrap();
    assert_eq!(again, patch);
    assert!(!round.contains("\"gap\""));
}

#[test]
fn apply_ops_rolls_back_state_and_pending_tx_while_keeping_revision_monotonic() {
    let mut store = TreeStore::default();
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .child(TreeSpec::new(n(2), NodeKind::Text).props(text_props("orig")))
        .child(TreeSpec::new(n(3), NodeKind::TextInput).props(input_props("draft")));
    store.replace_tree(tree).unwrap();
    store.set_want_rects([n(2)]).unwrap();
    assert!(!store.apply_op(&TreeOp::Blur).unwrap());
    assert!(!store.apply_ops(&[]).unwrap());

    let rev_before = store.revision();
    let v1 = store.subtree_version(n(1));
    let v2 = store.subtree_version(n(2));
    let v3 = store.subtree_version(n(3));

    let err = store
        .apply_ops(&[
            TreeOp::Create {
                id: n(4),
                kind: NodeKind::Box,
                key: None,
                props: NodeProps::default(),
            },
            TreeOp::SetText {
                id: n(2),
                text: "mutated".into(),
            },
            TreeOp::SetValue {
                id: n(3),
                value: "changed".into(),
                ack_seq: None,
                selection: None,
            },
            TreeOp::WantRects { ids: vec![n(4)] },
            TreeOp::Focus {
                id: n(3),
                ring: true,
            },
            TreeOp::SetRoot { id: Some(n(999)) },
        ])
        .unwrap_err();
    assert_eq!(
        err,
        PatchError::AtOp {
            index: 5,
            source: Box::new(PatchError::UnknownNode(n(999))),
        }
    );
    assert!(store.revision() > rev_before);
    assert_eq!(store.root(), Some(n(1)));
    assert_eq!(store.len(), 3);
    assert!(!store.contains(n(4)));
    assert_eq!(store.props_of(n(2)).unwrap().text.as_deref(), Some("orig"));
    assert_eq!(store.input_value(n(3)), Some("draft"));
    assert!(store.wants_rect(n(2)));
    assert!(!store.wants_rect(n(4)));
    assert_eq!(store.subtree_version(n(1)), v1);
    assert_eq!(store.subtree_version(n(2)), v2);
    assert_eq!(store.subtree_version(n(3)), v3);
    assert_eq!(store.drain_tx_cmds(), vec![crate::store::TxCmd::Blur]);

    // Single-op fast path preserves `AtOp { index: 0, .. }` and leaves state/tx clean.
    assert_eq!(
        store.apply_ops(&[TreeOp::Focus {
            id: n(999),
            ring: false,
        }]),
        Err(PatchError::AtOp {
            index: 0,
            source: Box::new(PatchError::UnknownNode(n(999))),
        })
    );
    assert!(store.drain_tx_cmds().is_empty());

    // `max_ops_per_patch == 0` allows empty batches and rejects single-op batches.
    let mut zero_cap = TreeStore::new(Limits {
        max_ops_per_patch: 0,
        ..Limits::default()
    });
    assert!(!zero_cap.apply_ops(&[]).unwrap());
    assert_eq!(
        zero_cap.apply_ops(&[TreeOp::Blur]),
        Err(PatchError::LimitExceeded {
            what: "patch ops",
            limit: 0,
        })
    );
}

#[test]
fn clear_drops_want_rects_and_controlled_input_syncs_max_len() {
    let mut store = TreeStore::default();
    assert!(!store.set_want_rects([n(42)]).unwrap());
    assert!(store.wants_rect(n(42)));
    assert!(store.apply_op(&TreeOp::Clear).unwrap());
    assert!(!store.wants_rect(n(42)));
    assert!(!store.apply_op(&TreeOp::Clear).unwrap());

    let mut props = input_props("");
    props.max_len = Some(3);
    store
        .apply_op(&TreeOp::Create {
            id: n(1),
            kind: NodeKind::TextInput,
            key: None,
            props,
        })
        .unwrap();
    assert!(store.set_want_rects([n(1)]).unwrap());
    assert_eq!(store.input(n(1)).unwrap().edit.max_len(), Some(3));
    store.input_edit_mut(n(1)).unwrap().insert("abcdef");
    assert_eq!(store.input_value(n(1)), Some("abc"));

    store
        .apply_op(&TreeOp::PatchProps {
            id: n(1),
            patch: PropsPatch {
                max_len: PropChange::Set(5),
                ..PropsPatch::default()
            },
        })
        .unwrap();
    assert_eq!(store.input(n(1)).unwrap().edit.max_len(), Some(5));
    store.input_edit_mut(n(1)).unwrap().insert("defg");
    assert_eq!(store.input_value(n(1)), Some("abcde"));

    store
        .apply_op(&TreeOp::PatchProps {
            id: n(1),
            patch: PropsPatch {
                max_len: PropChange::Clear,
                ..PropsPatch::default()
            },
        })
        .unwrap();
    assert_eq!(store.input(n(1)).unwrap().edit.max_len(), None);
    store.input_edit_mut(n(1)).unwrap().insert("fg");
    assert_eq!(store.input_value(n(1)), Some("abcdefg"));

    let mut updated = input_props("abcdefg");
    updated.max_len = Some(6);
    store
        .replace_tree(TreeSpec::new(n(1), NodeKind::TextInput).props(updated))
        .unwrap();
    assert_eq!(store.input(n(1)).unwrap().edit.max_len(), Some(6));

    assert!(store.apply_op(&TreeOp::Clear).unwrap());
    assert!(!store.wants_rect(n(1)));
}

#[test]
fn deep_tree_spec_clone_eq_debug_and_drop_do_not_overflow_stack() {
    use std::fmt::Write as _;

    struct CountSink(usize);
    impl std::fmt::Write for CountSink {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 += s.len();
            Ok(())
        }
    }

    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let depth = 10_000u32;
            let mut spec = TreeSpec::new(n(0), NodeKind::Box).key("leaf");
            for i in 1..=depth {
                spec = TreeSpec::new(n(i), NodeKind::Box).child(spec);
            }
            let cloned = spec.clone();
            assert_eq!(spec, cloned);

            let mut other = TreeSpec::new(n(0), NodeKind::Box).key("other");
            for i in 1..=depth {
                other = TreeSpec::new(n(i), NodeKind::Box).child(other);
            }
            assert_ne!(spec, other);

            let mut sink = CountSink(0);
            write!(&mut sink, "{spec:?}").unwrap();
            assert!(sink.0 > depth as usize);

            drop(cloned);
            drop(other);
            drop(spec);
        })
        .unwrap();
    handle.join().unwrap();
}

#[test]
fn embed_view_caps_uncapped_caller_max_depth() {
    let limits = crate::Limits { max_depth: 5_000, ..crate::Limits::default() };
    let mut host = crate::HeadlessEmbed::with_limits((200.0, 200.0), rune::Env::new(true, 1.0), limits);
    let mut spec = TreeSpec::new(n(0), NodeKind::Box);
    for i in 1..=2_000u32 {
        spec = TreeSpec::new(n(i), NodeKind::Box).child(spec);
    }
    host.replace_tree(spec).expect("store accepts tree within configured max_depth");
}
