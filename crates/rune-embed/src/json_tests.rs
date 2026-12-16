use super::{MountOptionsJson, parse_mount_options};
use crate::{
    ClipMode, ColorSpec, CursorKind, EmbedEvent, HostCommand, InputModeKind, ItemsAlign, Justify,
    NodeId, NodeKind, NodeProps, Patch, PropChange, PropsPatch, RoleKind, ScrollMode, TextAlign,
    TreeOp, TreeSpec,
};

fn round_trip<T>(value: &T) -> T
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let raw = serde_json::to_string(value).expect("serialize");
    let decoded: T = serde_json::from_str(&raw).expect("deserialize from str");
    assert_eq!(&decoded, value, "raw: {raw}");
    let val = serde_json::to_value(value).expect("to_value");
    let from_val: T = serde_json::from_value(val).expect("deserialize from Value");
    assert_eq!(&from_val, value, "raw: {raw}");
    decoded
}

#[test]
fn unit_enums_and_color_spec_round_trip() {
    assert_eq!(serde_json::to_string(&NodeKind::TextInput).unwrap(), "\"text_input\"");
    round_trip(&NodeKind::TextInput);
    round_trip(&ItemsAlign::Baseline);
    round_trip(&Justify::Evenly);
    round_trip(&TextAlign::Center);
    assert_eq!(
        serde_json::to_string(&ScrollMode::VerticalStickBottom).unwrap(),
        "\"vertical_stick_bottom\""
    );
    round_trip(&ScrollMode::VerticalStickBottom);
    round_trip(&CursorKind::NotAllowed);
    round_trip(&CursorKind::ResizeEw);
    round_trip(&InputModeKind::Decimal);
    assert_eq!(serde_json::to_string(&RoleKind::TabPanel).unwrap(), "\"tab_panel\"");
    round_trip(&RoleKind::TabPanel);
    round_trip(&RoleKind::ListItem);

    assert_eq!(
        serde_json::to_string(&ColorSpec::Hex("#112233".into())).unwrap(),
        "\"#112233\""
    );
    round_trip(&ColorSpec::Hex("#112233".into()));
    round_trip(&ColorSpec::Srgba([0.25, 0.5, 0.75, 1.0]));
    assert!(serde_json::from_str::<ColorSpec>("42").is_err());

    assert_eq!(
        serde_json::to_string(&ClipMode::Rounded { radius: 8.0 }).unwrap(),
        r#"{"mode":"rounded","radius":8.0}"#
    );
    round_trip(&ClipMode::Soft { fade: 4.0 });
    round_trip(&ClipMode::X);
    round_trip(&ClipMode::Y);
}

#[test]
fn tree_ops_events_and_commands_round_trip() {
    let props = NodeProps {
        w: Some(120.0),
        w_full: true,
        fill: Some(ColorSpec::Hex("#fff".into())),
        clip: Some(ClipMode::Rounded { radius: 6.0 }),
        role: Some(RoleKind::Button),
        focusable: Some(false),
        ..NodeProps::default()
    };
    let tree = TreeSpec::new(NodeId(1), NodeKind::Col)
        .key("root")
        .props(props.clone())
        .child(TreeSpec::new(NodeId(2), NodeKind::Text));
    let encoded_tree = serde_json::to_string(&tree).unwrap();
    assert!(!encoded_tree.contains("\"children\":[]"));
    round_trip(&tree);

    let patch = Patch::new()
        .push(TreeOp::Clear)
        .push(TreeOp::SetRoot { id: None })
        .push(TreeOp::Create {
            id: NodeId(3),
            kind: NodeKind::TextInput,
            key: None,
            props,
        })
        .push(TreeOp::SetKey { id: NodeId(3), key: Some("k".into()) })
        .push(TreeOp::PatchProps {
            id: NodeId(3),
            patch: PropsPatch {
                w: PropChange::Set(64.0),
                h: PropChange::Clear,
                disabled: Some(true),
                ..PropsPatch::default()
            },
        })
        .push(TreeOp::SetValue {
            id: NodeId(3),
            value: "hi".into(),
            ack_seq: Some(2),
            selection: Some([0, 2]),
        })
        .push(TreeOp::SetChildren { parent: NodeId(1), children: vec![NodeId(2), NodeId(3)] })
        .push(TreeOp::InsertChild { parent: NodeId(1), child: NodeId(4), index: None })
        .push(TreeOp::RemoveChild { parent: NodeId(1), child: NodeId(4) })
        .push(TreeOp::MoveChild { parent: NodeId(1), child: NodeId(3), index: 0 })
        .push(TreeOp::Remove { id: NodeId(3), recursive: true })
        .push(TreeOp::WantRects { ids: vec![NodeId(1)] })
        .push(TreeOp::Focus { id: NodeId(1), ring: true })
        .push(TreeOp::Blur)
        .push(TreeOp::ScrollTo { id: NodeId(1), x: 1.0, y: 2.0, instant: false })
        .push(TreeOp::ScrollIntoView { id: NodeId(1) });
    round_trip(&patch);

    // Ensure explicit null on SetRoot is preserved and omitted defaults on Remove/Focus work.
    assert_eq!(
        serde_json::to_string(&TreeOp::SetRoot { id: None }).unwrap(),
        r#"{"op":"set_root","id":null}"#
    );
    assert_eq!(
        serde_json::from_str::<TreeOp>(r#"{"op":"remove","id":9}"#).unwrap(),
        TreeOp::Remove { id: NodeId(9), recursive: false }
    );
    assert_eq!(
        serde_json::from_str::<TreeOp>(r#"{"id":9,"op":"focus"}"#).unwrap(),
        TreeOp::Focus { id: NodeId(9), ring: false }
    );

    for ev in [
        EmbedEvent::Press { id: NodeId(1), key: None },
        EmbedEvent::DoublePress { id: NodeId(1), key: Some("k".into()) },
        EmbedEvent::Input { id: NodeId(1), key: None, value: "a".into(), seq: 1, anchor: 0, focus: 1 },
        EmbedEvent::Submit { id: NodeId(1), key: None, value: "a".into(), seq: 1 },
        EmbedEvent::Focus { id: NodeId(1), key: None, focused: true },
        EmbedEvent::Hover { id: NodeId(1), key: Some("h".into()), hovered: false },
        EmbedEvent::LayoutRect { id: NodeId(1), key: None, rect: [0.0, 1.0, 2.0, 3.0], scale: 2.0 },
        EmbedEvent::Error { message: "boom".into() },
        EmbedEvent::Unmounted,
    ] {
        round_trip(&ev);
    }

    assert_eq!(
        serde_json::to_string(&EmbedEvent::Press { id: NodeId(1), key: None }).unwrap(),
        r#"{"type":"press","id":1}"#
    );

    round_trip(&HostCommand::ReplaceTree { tree });
    round_trip(&HostCommand::Patch { ops: vec![TreeOp::Blur] });
    round_trip(&HostCommand::WantRects { ids: vec![NodeId(1)] });
    round_trip(&HostCommand::Focus { id: NodeId(1), ring: true });
    round_trip(&HostCommand::Blur);
    round_trip(&HostCommand::ScrollTo { id: NodeId(1), x: 0.0, y: 10.0, instant: true });
    round_trip(&HostCommand::ScrollIntoView { id: NodeId(1) });
    round_trip(&HostCommand::Unmount);
}

#[test]
fn mount_options_parses_defaults_and_fields() {
    assert_eq!(parse_mount_options("{}").unwrap(), MountOptionsJson::default());
    assert_eq!(
        parse_mount_options(r#"{"width":320,"height":null,"transparent":true,"unknown":1}"#).unwrap(),
        MountOptionsJson {
            width: Some(320.0),
            height: None,
            transparent: true,
            fit_content_height: false,
        }
    );
}

#[test]
fn rejects_duplicate_json_fields_in_tagged_enums_nested_payloads_and_mount_options() {
    for raw in [
        r#"{"cmd":"blur","cmd":"unmount"}"#,
        r#"{"cmd":"focus","id":1,"id":2}"#,
        r#"{"cmd":"replace_tree","tree":{"id":1,"id":2,"kind":"box"}}"#,
    ] {
        let err = serde_json::from_str::<HostCommand>(raw).expect_err(raw);
        assert!(err.to_string().contains("duplicate field"), "{raw}: {err}");
    }
    assert!(serde_json::from_str::<TreeOp>(r#"{"op":"blur","op":"clear"}"#).is_err());
    assert!(serde_json::from_str::<TreeOp>(r#"{"op":"patch_props","id":1,"patch":{"w":1,"w":2}}"#).is_err());
    assert!(serde_json::from_str::<EmbedEvent>(r#"{"type":"unmounted","type":"blur"}"#).is_err());
    assert!(serde_json::from_str::<ClipMode>(r#"{"mode":"x","mode":"y"}"#).is_err());
    assert!(parse_mount_options(r#"{"width":10,"width":20}"#).is_err());
    assert!(parse_mount_options(r#"{"transparent":true,"transparent":false}"#).is_err());
}

#[test]
fn positional_seq_decoding_for_embed_structs() {
    let tree: TreeSpec = serde_json::from_str(r#"[1,"col","root"]"#).unwrap();
    assert_eq!(tree.id, NodeId(1));
    assert_eq!(tree.kind, NodeKind::Col);
    assert_eq!(tree.key.as_deref(), Some("root"));
    assert!(tree.children.is_empty());
    assert!(serde_json::from_str::<TreeSpec>(r#"[1]"#).is_err());

    let patch: Patch = serde_json::from_str(r#"[[{"op":"blur"}]]"#).unwrap();
    assert_eq!(patch.ops, vec![TreeOp::Blur]);
    assert!(serde_json::from_str::<Patch>(r#"[]"#).is_err());

    let props: NodeProps = serde_json::from_str("[100.0, null, true]").unwrap();
    assert_eq!(props.w, Some(100.0));
    assert_eq!(props.h, None);
    assert!(props.w_full);

    let pp: PropsPatch = serde_json::from_str("[120.0, null, true]").unwrap();
    assert_eq!(pp.w, PropChange::Set(120.0));
    assert_eq!(pp.h, PropChange::Clear);
    assert_eq!(pp.w_full, Some(true));
    assert_eq!(pp.gap, PropChange::Keep);

    assert_eq!(
        parse_mount_options("[320, 240, true]").unwrap(),
        MountOptionsJson {
            width: Some(320.0),
            height: Some(240.0),
            transparent: true,
            fit_content_height: false,
        }
    );
}