use rune_json::{ParseOptions, parse_with};

use super::{
    Decode, Encode, MountOptionsJson, from_str, parse_mount_options, parse_node_ids, to_string,
};
use crate::{
    ClipMode, ColorSpec, CursorKind, EmbedEvent, HostCommand, InputModeKind, ItemsAlign, Justify,
    Limits, NodeId, NodeKind, NodeProps, Patch, PropChange, PropsPatch, RoleKind, ScrollMode,
    TextAlign, TreeOp, TreeSpec,
};

fn round_trip<T>(value: &T) -> T
where
    T: Encode + Decode + PartialEq + std::fmt::Debug,
{
    let raw = to_string(value).expect("serialize");
    let decoded: T = from_str(&raw).expect("deserialize from str");
    assert_eq!(&decoded, value, "raw: {raw}");
    let doc = parse_with(&raw, ParseOptions::new().reject_duplicate_keys(true))
        .expect("parse into tape");
    let from_node = T::decode(doc.root()).expect("decode from Node");
    assert_eq!(&from_node, value, "raw: {raw}");
    decoded
}

#[test]
fn unit_enums_and_color_spec_round_trip() {
    assert_eq!(to_string(&NodeKind::TextInput).unwrap(), "\"text_input\"");
    round_trip(&NodeKind::TextInput);
    round_trip(&ItemsAlign::Baseline);
    round_trip(&Justify::Evenly);
    round_trip(&TextAlign::Center);
    assert_eq!(
        to_string(&ScrollMode::VerticalStickBottom).unwrap(),
        "\"vertical_stick_bottom\""
    );
    round_trip(&ScrollMode::VerticalStickBottom);
    round_trip(&CursorKind::NotAllowed);
    round_trip(&CursorKind::ResizeEw);
    round_trip(&InputModeKind::Decimal);
    assert_eq!(to_string(&RoleKind::TabPanel).unwrap(), "\"tab_panel\"");
    round_trip(&RoleKind::TabPanel);
    round_trip(&RoleKind::ListItem);

    assert_eq!(
        to_string(&ColorSpec::Hex("#112233".into())).unwrap(),
        "\"#112233\""
    );
    round_trip(&ColorSpec::Hex("#112233".into()));
    round_trip(&ColorSpec::Srgba([0.25, 0.5, 0.75, 1.0]));
    assert!(from_str::<ColorSpec>("42").is_err());

    assert_eq!(
        to_string(&ClipMode::Rounded { radius: 8.0 }).unwrap(),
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
    let encoded_tree = to_string(&tree).unwrap();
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
        to_string(&TreeOp::SetRoot { id: None }).unwrap(),
        r#"{"op":"set_root","id":null}"#
    );
    assert_eq!(
        from_str::<TreeOp>(r#"{"op":"remove","id":9}"#).unwrap(),
        TreeOp::Remove { id: NodeId(9), recursive: false }
    );
    assert_eq!(
        from_str::<TreeOp>(r#"{"id":9,"op":"focus"}"#).unwrap(),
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
        to_string(&EmbedEvent::Press { id: NodeId(1), key: None }).unwrap(),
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
fn mount_options_and_node_ids_parse_defaults_and_fields() {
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

    assert_eq!(parse_node_ids("[]").unwrap(), Vec::new());
    assert_eq!(
        parse_node_ids("[1, 2, 3]").unwrap(),
        vec![NodeId(1), NodeId(2), NodeId(3)]
    );
    assert!(parse_node_ids("[-1]").is_err());
    assert!(parse_node_ids("[1.5]").is_err());
    assert!(parse_node_ids("{}").is_err());
}

#[test]
fn rejects_duplicate_json_fields_in_tagged_enums_nested_payloads_and_mount_options() {
    for raw in [
        r#"{"cmd":"blur","cmd":"unmount"}"#,
        r#"{"cmd":"blur","\u0063md":"unmount"}"#,
        r#"{"cmd":"focus","id":1,"id":2}"#,
        r#"{"cmd":"replace_tree","tree":{"id":1,"id":2,"kind":"box"}}"#,
    ] {
        let err = from_str::<HostCommand>(raw).expect_err(raw);
        assert!(err.to_string().contains("duplicate key"), "{raw}: {err}");
    }
    assert!(from_str::<TreeOp>(r#"{"op":"blur","op":"clear"}"#).is_err());
    assert!(from_str::<TreeOp>(r#"{"op":"patch_props","id":1,"patch":{"w":1,"w":2}}"#).is_err());
    assert!(from_str::<EmbedEvent>(r#"{"type":"unmounted","type":"blur"}"#).is_err());
    assert!(from_str::<ClipMode>(r#"{"mode":"x","mode":"y"}"#).is_err());
    assert!(parse_mount_options(r#"{"width":10,"width":20}"#).is_err());
    assert!(parse_mount_options(r#"{"transparent":true,"transparent":false}"#).is_err());
}

#[test]
fn positional_seq_decoding_for_embed_structs() {
    let tree: TreeSpec = from_str(r#"[1,"col","root"]"#).unwrap();
    assert_eq!(tree.id, NodeId(1));
    assert_eq!(tree.kind, NodeKind::Col);
    assert_eq!(tree.key.as_deref(), Some("root"));
    assert!(tree.children.is_empty());
    assert!(from_str::<TreeSpec>(r#"[1]"#).is_err());
    assert!(from_str::<TreeSpec>(r#"[1,"col",null,{},[],0]"#).is_err());

    let patch: Patch = from_str(r#"[[{"op":"blur"}]]"#).unwrap();
    assert_eq!(patch.ops, vec![TreeOp::Blur]);
    assert!(from_str::<Patch>(r#"[]"#).is_err());
    assert!(from_str::<Patch>(r#"[[{"op":"blur"}],0]"#).is_err());

    let props: NodeProps = from_str("[100.0, null, true]").unwrap();
    assert_eq!(props.w, Some(100.0));
    assert_eq!(props.h, None);
    assert!(props.w_full);

    let pp: PropsPatch = from_str("[120.0, null, true]").unwrap();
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
    assert!(parse_mount_options("[1, 2, true, false, 0]").is_err());
}

#[test]
fn f32_boundaries_and_non_finite_rejection() {
    let ev = EmbedEvent::LayoutRect {
        id: NodeId(1),
        key: None,
        rect: [0.1, 1e-6, 1e12, -0.0],
        scale: 1e13,
    };
    let encoded = to_string(&ev).unwrap();
    assert_eq!(
        encoded,
        r#"{"type":"layout_rect","id":1,"rect":[0.1,0.000001,1000000000000.0,-0.0],"scale":1e+13}"#
    );
    round_trip(&ev);

    let small = ClipMode::Soft { fade: 1e-7 };
    assert_eq!(to_string(&small).unwrap(), r#"{"mode":"soft","fade":1e-7}"#);

    assert!(to_string(&ClipMode::Rounded { radius: f32::NAN }).is_err());
    assert!(to_string(&ClipMode::Rounded { radius: f32::INFINITY }).is_err());
    assert!(from_str::<ClipMode>(r#"{"mode":"rounded","radius":1e308}"#).is_err());
    assert!(from_str::<HostCommand>("42").is_err());
}

#[test]
fn default_max_depth_tree_spec_round_trips_and_rejects_over_budget() {
    let depth = Limits::default().max_depth as u32;
    let mut tree = TreeSpec::new(NodeId(depth), NodeKind::Text)
        .key("leaf")
        .props(NodeProps {
            corners: Some([1.0, 2.0, 3.0, 4.0]),
            ..NodeProps::default()
        });
    for id in (0..depth).rev() {
        tree = TreeSpec::new(NodeId(id), NodeKind::Col).child(tree);
    }

    let raw_cmd = to_string(&HostCommand::ReplaceTree { tree }).expect("encode deep command");
    let HostCommand::ReplaceTree { tree: decoded } =
        from_str::<HostCommand>(&raw_cmd).expect("decode default max_depth command")
    else {
        panic!("expected replace_tree command");
    };
    let mut cur = &decoded;
    for expected in 0..=depth {
        assert_eq!(cur.id, NodeId(expected));
        if expected == depth {
            assert_eq!(cur.key.as_deref(), Some("leaf"));
            assert_eq!(cur.props.corners, Some([1.0, 2.0, 3.0, 4.0]));
            assert!(cur.children.is_empty());
        } else {
            assert_eq!(cur.children.len(), 1);
            cur = &cur.children[0];
        }
    }

    // Verify duplicate-field rejection when `TreeSpec::decode` is called directly without parser dedup.
    for dup in [
        r#"{"id":1,"id":2,"kind":"box"}"#,
        r#"{"id":1,"kind":"box","kind":"col"}"#,
        r#"{"id":1,"kind":"box","key":"a","key":"b"}"#,
        r#"{"id":1,"kind":"box","props":{},"props":{}}"#,
        r#"{"id":1,"kind":"col","children":[],"children":[]}"#,
    ] {
        let doc = parse_with(dup, ParseOptions::new()).expect("parse with duplicates allowed");
        let err = TreeSpec::decode(doc.root()).expect_err(dup);
        assert!(err.to_string().contains("duplicate field"), "{dup}: {err}");
    }
    assert!(from_str::<TreeSpec>(r#"{"id":1,"kind":"col","children":null}"#).is_err());
    assert!(from_str::<TreeSpec>(r#"[1,"col",null,{},null]"#).is_err());

    // Verify mixed object/positional branching with `children` before `id`/`kind`.
    let branched_raw = concat!(
        r#"{"children":[[2,"col",null,{},[[4,"text"],[5,"spacer"]]],"#,
        r#"{"id":3,"kind":"box"}],"id":1,"kind":"col"}"#,
    );
    let branched: TreeSpec = from_str(branched_raw).expect("decode mixed object/positional tree");
    let encoded_branched = to_string(&branched).expect("encode branched tree");
    let reparsed_branched: TreeSpec = from_str(&encoded_branched).expect("reparse branched tree");
    assert_eq!(reparsed_branched, branched);
    assert_eq!(branched.children[0].children.len(), 2);
    assert_eq!(branched.children[1].id, NodeId(3));

    // Payloads exceeding the 512-container wire depth budget are rejected by `from_str`.
    let mut over = String::new();
    for _ in 0..=300 {
        over.push_str(r#"{"id":1,"kind":"col","children":["#);
    }
    over.push_str(r#"{"id":2,"kind":"box"}"#);
    for _ in 0..=300 {
        over.push_str("]}");
    }
    assert!(from_str::<TreeSpec>(&over).is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deep_tree_spec_encode_decode_and_drop_on_small_stack() {
    use std::fmt::Write as _;

    const DEPTH: u32 = 2_000;

    fn assert_chain(root: &TreeSpec) {
        let mut cur = root;
        for expected in 0..=DEPTH {
            assert_eq!(cur.id, NodeId(expected));
            if expected == DEPTH {
                assert_eq!(cur.kind, NodeKind::Text);
                assert!(cur.children.is_empty());
            } else {
                assert_eq!(cur.kind, NodeKind::Col);
                assert_eq!(cur.children.len(), 1);
                cur = &cur.children[0];
            }
        }
    }

    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut tree = TreeSpec::new(NodeId(DEPTH), NodeKind::Text);
            for id in (0..DEPTH).rev() {
                tree = TreeSpec::new(NodeId(id), NodeKind::Col).child(tree);
            }
            let raw = to_string(&tree).expect("encode deep TreeSpec");
            let opts = ParseOptions::new()
                .max_depth(DEPTH as usize * 2 + 16)
                .reject_duplicate_keys(true);
            let doc = parse_with(&raw, opts).expect("parse deep TreeSpec tape");
            let decoded = TreeSpec::decode(doc.root()).expect("decode deep TreeSpec");
            assert_chain(&decoded);
            drop(decoded);
            drop(doc);
            drop(raw);
            drop(tree);

            let mut pos = String::new();
            for id in 0..DEPTH {
                write!(pos, r#"[{id},"col",null,{{}},["#).expect("write prefix");
            }
            let leaf_id = DEPTH;
            write!(pos, r#"[{leaf_id},"text"]"#).expect("write leaf");
            for _ in 0..DEPTH {
                pos.push_str("]]");
            }
            let pos_doc = parse_with(&pos, opts).expect("parse deep positional TreeSpec tape");
            let pos_decoded =
                TreeSpec::decode(pos_doc.root()).expect("decode deep positional TreeSpec");
            assert_chain(&pos_decoded);
            drop(pos_decoded);
        })
        .expect("spawn 256 KiB stack thread");
    handle
        .join()
        .expect("256 KiB stack thread completed without overflow");
}
