use std::sync::{Arc, Mutex};

use rune::{Env, Key, KeyEvent, Mods};

use crate::{
    ColorSpec, EmbedEvent, EmbedOptions, HeadlessEmbed, HostCommand, NodeId, NodeKind, NodeProps,
    Patch, PatchError, PropChange, PropsPatch, ScrollMode, TreeOp, TreeSpec, build_app,
};

fn n(id: u32) -> NodeId {
    NodeId(id)
}

#[test]
fn counter_press_and_incremental_text_patch() {
    let mut host = HeadlessEmbed::new((400.0, 300.0), Env::new(true, 1.0));
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .key("root")
        .props(NodeProps {
            w_full: true,
            h_full: true,
            pad: Some(16.0),
            gap: Some(8.0),
            ..NodeProps::default()
        })
        .child(
            TreeSpec::new(n(2), NodeKind::Text)
                .key("label")
                .props(NodeProps {
                    text: Some("Count: 0".into()),
                    color: Some(ColorSpec::Hex("#ffffff".into())),
                    ..NodeProps::default()
                }),
        )
        .child(
            TreeSpec::new(n(3), NodeKind::Box)
                .key("inc")
                .props(NodeProps {
                    w: Some(100.0),
                    h: Some(36.0),
                    radius: Some(6.0),
                    fill: Some(ColorSpec::Hex("#3366ff".into())),
                    on_press: true,
                    label: Some("Increment".into()),
                    ..NodeProps::default()
                }),
        );

    host.replace_tree(tree).unwrap();
    host.frame(0.0);

    let commits_before_click = host.runtime().stats.commits;
    host.click_node(n(3));
    let events = host.drain_events();
    assert_eq!(
        events,
        vec![EmbedEvent::Press {
            id: n(3),
            key: Some("inc".into()),
        }]
    );
    // Pure event forwarding calls tx.live_only() instead of rebuilding Rust's view prematurely.
    assert_eq!(host.runtime().stats.commits, commits_before_click);

    // Apply incremental SetText patch; only label + root versions change.
    let v_btn_before = host.store().subtree_version(n(3)).unwrap();
    assert!(
        host.apply_ops(&[TreeOp::SetText {
            id: n(2),
            text: "Count: 1".into(),
        }])
        .unwrap()
    );
    assert_eq!(host.store().subtree_version(n(3)).unwrap(), v_btn_before);
    host.frame(1.0 / 60.0);
    assert_eq!(
        host.store().props_of(n(2)).unwrap().text.as_deref(),
        Some("Count: 1")
    );
}

#[test]
fn controlled_text_input_typing_seq_fencing_and_submit() {
    let mut host = HeadlessEmbed::new((400.0, 200.0), Env::new(true, 1.0));
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .props(NodeProps {
            w_full: true,
            h_full: true,
            ..NodeProps::default()
        })
        .child(
            TreeSpec::new(n(2), NodeKind::TextInput)
                .key("search")
                .props(NodeProps {
                    w: Some(240.0),
                    h: Some(32.0),
                    value: Some(String::new()),
                    placeholder: Some("Filter…".into()),
                    single_line: true,
                    on_input: true,
                    on_submit: true,
                    on_focus: true,
                    label: Some("Search".into()),
                    ..NodeProps::default()
                }),
        );

    host.replace_tree(tree).unwrap();
    host.frame(0.0);
    host.click_node(n(2));

    let focus_events = host.drain_events();
    assert!(focus_events.contains(&EmbedEvent::Focus {
        id: n(2),
        key: Some("search".into()),
        focused: true,
    }));

    // Type 'a' then 'b'.
    for ch in ["a", "b"] {
        host.key(KeyEvent {
            key: Key::Text(ch.into()),
            mods: Mods::default(),
        });
        host.frame(1.0 / 60.0);
    }

    let events = host.drain_events();
    assert_eq!(
        events,
        vec![
            EmbedEvent::Input {
                id: n(2),
                key: Some("search".into()),
                value: "a".into(),
                seq: 1,
                anchor: 1,
                focus: 1,
            },
            EmbedEvent::Input {
                id: n(2),
                key: Some("search".into()),
                value: "ab".into(),
                seq: 2,
                anchor: 2,
                focus: 2,
            },
        ]
    );

    // Late echo for seq=1 must NOT clobber "ab".
    assert!(
        !host
            .apply_ops(&[TreeOp::SetValue {
                id: n(2),
                value: "a".into(),
                ack_seq: Some(1),
                selection: None,
            }])
            .unwrap()
    );
    assert_eq!(host.store().input_value(n(2)), Some("ab"));

    // Controlled server transform acknowledging seq=2 updates to uppercase.
    assert!(
        host.apply_ops(&[TreeOp::SetValue {
            id: n(2),
            value: "AB".into(),
            ack_seq: Some(2),
            selection: Some([2, 2]),
        }])
        .unwrap()
    );
    host.frame(1.0 / 60.0);
    assert_eq!(host.store().input_value(n(2)), Some("AB"));

    // Press Enter to submit.
    host.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    host.frame(1.0 / 60.0);
    assert_eq!(
        host.drain_events(),
        vec![EmbedEvent::Submit {
            id: n(2),
            key: Some("search".into()),
            value: "AB".into(),
            seq: 2,
        }]
    );
}

#[test]
fn want_rects_reports_layout_rects_with_scale_without_rebuild_loop() {
    let mut host = HeadlessEmbed::new((320.0, 240.0), Env::new(true, 2.0));
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .props(NodeProps {
            w_full: true,
            h_full: true,
            pad: Some(12.0),
            ..NodeProps::default()
        })
        .child(
            TreeSpec::new(n(2), NodeKind::Box)
                .key("card")
                .props(NodeProps {
                    w: Some(120.0),
                    h: Some(48.0),
                    ..NodeProps::default()
                }),
        );
    host.replace_tree(tree).unwrap();
    host.want_rects([n(2)]).unwrap();

    for _ in 0..4 {
        host.frame(1.0 / 60.0);
    }
    let rects: Vec<_> = host
        .drain_events()
        .into_iter()
        .filter(|e| matches!(e, EmbedEvent::LayoutRect { .. }))
        .collect();
    assert_eq!(
        rects,
        vec![EmbedEvent::LayoutRect {
            id: n(2),
            key: Some("card".into()),
            rect: [12.0, 12.0, 120.0, 48.0],
            scale: 2.0,
        }]
    );

    // Additional idle frames must not re-emit or trigger view commits.
    let commits = host.runtime().stats.commits;
    for _ in 0..6 {
        host.frame(1.0 / 60.0);
    }
    assert!(host.drain_events().is_empty());
    assert_eq!(host.runtime().stats.commits, commits);

    // Resizing via PatchProps emits the new layout rect.
    host.apply_ops(&[TreeOp::PatchProps {
        id: n(2),
        patch: PropsPatch {
            w: PropChange::Set(180.0),
            ..PropsPatch::default()
        },
    }])
    .unwrap();
    for _ in 0..3 {
        host.frame(1.0 / 60.0);
    }
    let updated = host.drain_events();
    assert_eq!(
        updated,
        vec![EmbedEvent::LayoutRect {
            id: n(2),
            key: Some("card".into()),
            rect: [12.0, 12.0, 180.0, 48.0],
            scale: 2.0,
        }]
    );
}

#[test]
fn keyed_list_of_1000_rows_patches_single_row_incrementally() {
    let mut host = HeadlessEmbed::new((400.0, 600.0), Env::new(true, 1.0));
    let mut root = TreeSpec::new(n(1), NodeKind::Col).props(NodeProps {
        w_full: true,
        h_full: true,
        scroll: Some(ScrollMode::Vertical),
        ..NodeProps::default()
    });
    for i in 0..1_000u32 {
        let id = n(i + 2);
        root = root.child(
            TreeSpec::new(id, NodeKind::Row)
                .key(format!("row-{i}"))
                .props(NodeProps {
                    w_full: true,
                    h: Some(24.0),
                    ..NodeProps::default()
                })
                .child(
                    TreeSpec::new(n(i + 10_002), NodeKind::Text).props(NodeProps {
                        text: Some(format!("Row {i}")),
                        ..NodeProps::default()
                    }),
                ),
        );
    }
    host.replace_tree(root).unwrap();
    host.frame(0.0);
    assert_eq!(host.store().len(), 2_001);

    let untouched_v = host.store().subtree_version(n(500)).unwrap();
    let target_text = n(10_002 + 42);
    let target_row = n(2 + 42);
    host.apply_patch(&Patch::new().push(TreeOp::SetText {
        id: target_text,
        text: "Row 42 (edited)".into(),
    }))
    .unwrap();
    assert_eq!(host.store().subtree_version(n(500)).unwrap(), untouched_v);
    assert!(host.store().subtree_version(target_row).unwrap() > untouched_v);

    host.frame(1.0 / 60.0);
    assert_eq!(host.node_rect(n(2)).unwrap()[3], 24.0);
}

#[test]
fn focus_blur_and_hover_events() {
    let mut host = HeadlessEmbed::new((300.0, 200.0), Env::new(true, 1.0));
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .props(NodeProps {
            w_full: true,
            h_full: true,
            ..NodeProps::default()
        })
        .child(
            TreeSpec::new(n(2), NodeKind::Box)
                .key("btn")
                .props(NodeProps {
                    w: Some(100.0),
                    h: Some(40.0),
                    focusable: Some(true),
                    on_focus: true,
                    on_hover: true,
                    label: Some("Action".into()),
                    ..NodeProps::default()
                }),
        );
    host.replace_tree(tree).unwrap();
    host.frame(0.0);

    host.focus(n(2), true).unwrap();
    host.frame(1.0 / 60.0);
    assert_eq!(
        host.runtime().presented_focus_key(),
        Some(n(2).element_key().as_str())
    );
    assert!(host.drain_events().contains(&EmbedEvent::Focus {
        id: n(2),
        key: Some("btn".into()),
        focused: true,
    }));

    host.blur();
    host.frame(1.0 / 60.0);
    assert_eq!(host.runtime().presented_focus_key(), None);
    assert!(host.drain_events().contains(&EmbedEvent::Focus {
        id: n(2),
        key: Some("btn".into()),
        focused: false,
    }));

    host.pointer_move(50.0, 20.0);
    host.frame(1.0 / 60.0);
    assert!(host.drain_events().contains(&EmbedEvent::Hover {
        id: n(2),
        key: Some("btn".into()),
        hovered: true,
    }));
}

#[test]
fn unmount_emits_once_and_is_idempotent() {
    let (_app, handle) = build_app(EmbedOptions::new().title("Embed").size(320.0, 240.0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    handle.set_on_event(move |ev| seen_clone.lock().unwrap().push(ev));

    assert!(handle.is_mounted());
    handle.unmount();
    assert!(!handle.is_mounted());
    handle.unmount();
    assert_eq!(*seen.lock().unwrap(), vec![EmbedEvent::Unmounted]);
}

#[cfg(feature = "json")]
#[test]
fn json_command_and_event_wire_round_trip() {
    use crate::{
        dispatch_ndjson_line, encode_event_json, encode_events_json, parse_command_json,
        parse_patch_json, parse_tree_json,
    };

    let tree_json = r#"{"id":1,"kind":"col","key":"root","props":{"w_full":true,"h_full":true},"children":[{"id":2,"kind":"text","props":{"text":"Hello"}}]}"#;
    let tree = parse_tree_json(tree_json).unwrap();
    let mut host = HeadlessEmbed::new((200.0, 100.0), Env::default());
    host.replace_tree(tree).unwrap();
    host.frame(0.0);

    let patch_json =
        r#"{"ops":[{"op":"set_text","id":2,"text":"World"},{"op":"want_rects","ids":[2]}]}"#;
    let patch = parse_patch_json(patch_json).unwrap();
    assert!(host.apply_patch(&patch).unwrap());
    assert_eq!(
        host.store().props_of(n(2)).unwrap().text.as_deref(),
        Some("World")
    );

    let cmd = parse_command_json(r#"{"cmd":"blur"}"#).unwrap();
    assert_eq!(cmd, HostCommand::Blur);
    assert!(host.dispatch(cmd).unwrap());
    assert!(!host.dispatch(HostCommand::Unmount).unwrap());

    let evs = host.drain_events();
    assert_eq!(evs, vec![EmbedEvent::Unmounted]);
    assert_eq!(
        encode_event_json(&evs[0]).unwrap(),
        r#"{"type":"unmounted"}"#
    );
    assert_eq!(
        encode_events_json(&evs).unwrap(),
        r#"[{"type":"unmounted"}]"#
    );

    // NDJSON dispatch ignores blank lines and returns false on unmount.
    let (_app, handle) = build_app(EmbedOptions::new());
    assert!(dispatch_ndjson_line(&handle, "   ").unwrap());
    assert!(!dispatch_ndjson_line(&handle, r#"{"cmd":"unmount"}"#).unwrap());
    assert!(!handle.is_mounted());
}

#[test]
fn failed_patch_skips_tx_flush_and_layout_rect_sanitizes_non_finite_values() {
    let mut host = HeadlessEmbed::new((320.0, 240.0), Env::new(true, 1.0));
    let tree = TreeSpec::new(n(1), NodeKind::Col)
        .props(NodeProps {
            w_full: true,
            h_full: true,
            ..NodeProps::default()
        })
        .child(
            TreeSpec::new(n(2), NodeKind::Box)
                .key("first")
                .props(NodeProps {
                    w: Some(80.0),
                    h: Some(32.0),
                    focusable: Some(true),
                    on_focus: true,
                    ..NodeProps::default()
                }),
        )
        .child(
            TreeSpec::new(n(3), NodeKind::Box)
                .key("second")
                .props(NodeProps {
                    w: Some(80.0),
                    h: Some(32.0),
                    focusable: Some(true),
                    on_focus: true,
                    ..NodeProps::default()
                }),
        );
    host.replace_tree(tree).unwrap();
    host.frame(0.0);
    host.focus(n(2), true).unwrap();
    host.frame(1.0 / 60.0);
    drop(host.drain_events());
    assert_eq!(
        host.runtime().presented_focus_key(),
        Some(n(2).element_key().as_str())
    );

    let commits_before = host.runtime().stats.commits;
    let err = host
        .apply_ops(&[
            TreeOp::Create {
                id: n(4),
                kind: NodeKind::Box,
                key: None,
                props: NodeProps::default(),
            },
            TreeOp::Focus {
                id: n(3),
                ring: true,
            },
            TreeOp::Blur,
            TreeOp::SetRoot { id: Some(n(999)) },
        ])
        .unwrap_err();
    assert_eq!(
        err,
        PatchError::AtOp {
            index: 3,
            source: Box::new(PatchError::UnknownNode(n(999))),
        }
    );
    assert!(!host.store().contains(n(4)));
    assert_eq!(host.runtime().stats.commits, commits_before);
    host.frame(1.0 / 60.0);
    assert_eq!(host.runtime().stats.commits, commits_before);
    assert_eq!(
        host.runtime().presented_focus_key(),
        Some(n(2).element_key().as_str())
    );
    assert!(host.drain_events().is_empty());

    let (rect, scale) = crate::view::sanitize_layout_rect(
        [-0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
        f32::NAN,
    );
    assert_eq!(rect, [0.0, 0.0, 0.0, 0.0]);
    assert!(rect.iter().all(|v| v.to_bits() == 0.0_f32.to_bits()));
    assert_eq!(scale, 1.0);

    for bad_scale in [0.0, -0.0, -2.0, f32::INFINITY, f32::NEG_INFINITY] {
        let (r, s) = crate::view::sanitize_layout_rect([-4.5, 0.0, 100.0, 50.0], bad_scale);
        assert_eq!(r, [-4.5, 0.0, 100.0, 50.0]);
        assert_eq!(s, 1.0);
    }
    let (_, good_scale) = crate::view::sanitize_layout_rect([1.0, 2.0, 3.0, 4.0], 2.5);
    assert_eq!(good_scale, 2.5);

    #[cfg(feature = "json")]
    {
        let encoded = crate::encode_event_json(&EmbedEvent::LayoutRect {
            id: n(2),
            key: None,
            rect,
            scale,
        })
        .unwrap();
        assert_eq!(
            encoded,
            r#"{"type":"layout_rect","id":2,"rect":[0.0,0.0,0.0,0.0],"scale":1.0}"#
        );
    }
}
