//! Focused tests for Linux AT-SPI2 `EditableText` dispatch and `set_application_name`.

use std::sync::{Arc, Mutex};

use rune_dbus::{Decoder, EncodedBody};

use crate::geometry::Rect;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{
    Action, ActionData, ActionHandler, ActionRequest, Role, TextEdit, TextPosition, TextSelection,
};

use super::adapter::{EventSink, TreeAdapter, next_adapter_id};
use super::context::{ActionHandlerMutex, AppContext, get_or_init_app_context, set_application_name};
use super::interfaces::EditableTextInterface;
use super::node::PlatformRoot;
use super::wire::WindowBounds;

struct RecordActions(Arc<Mutex<Vec<ActionRequest>>>);

impl ActionHandler for RecordActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.lock().unwrap().push(request);
    }
}

fn make_field_adapter(
    role: Role,
    read_only: bool,
    disabled: bool,
) -> (TreeAdapter, Arc<Mutex<Vec<ActionRequest>>>) {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(role);
    field.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
    field.set_value("some words");
    field.set_children(vec![NodeId(2)]);
    field.add_action(Action::SetValue);
    field.add_action(Action::ReplaceSelectedText);
    if read_only {
        field.set_read_only();
    }
    if disabled {
        field.set_disabled();
    }

    let mut run = Node::new(Role::TextRun);
    run.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
    run.set_value("some words");
    run.set_character_lengths(vec![1; 10]);

    let update = TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field), (NodeId(2), run)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    };
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let log = Arc::new(Mutex::new(Vec::new()));
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(log),
        update,
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(RecordActions(Arc::clone(&recorded)))),
    );
    (adapter, recorded)
}

fn decode_bool(body: &EncodedBody) -> bool {
    assert_eq!(body.signature.as_str(), "b");
    let mut dec = Decoder::new(&body.bytes, false, &[]);
    dec.read_bool().expect("decode bool")
}

fn call_insert(iface: &EditableTextInterface, pos: i32, text: &str, len: i32) -> bool {
    let enc = EncodedBody::encode(&(pos, text, len)).expect("encode isi");
    let mut dec = Decoder::new(&enc.bytes, false, &[]);
    decode_bool(&iface.dispatch("InsertText", &mut dec).expect("InsertText"))
}

fn call_ii_bool(iface: &EditableTextInterface, member: &str, a: i32, b: i32) -> bool {
    let enc = EncodedBody::encode(&(a, b)).expect("encode ii");
    let mut dec = Decoder::new(&enc.bytes, false, &[]);
    decode_bool(&iface.dispatch(member, &mut dec).expect(member))
}

fn call_copy(iface: &EditableTextInterface, a: i32, b: i32) {
    let enc = EncodedBody::encode(&(a, b)).expect("encode ii");
    let mut dec = Decoder::new(&enc.bytes, false, &[]);
    let reply = iface.dispatch("CopyText", &mut dec).expect("CopyText");
    assert_eq!(reply.signature.as_str(), "");
    assert!(reply.bytes.is_empty());
}

fn call_paste(iface: &EditableTextInterface, pos: i32) -> bool {
    let enc = EncodedBody::encode(&(pos,)).expect("encode i");
    let mut dec = Decoder::new(&enc.bytes, false, &[]);
    decode_bool(&iface.dispatch("PasteText", &mut dec).expect("PasteText"))
}

#[test]
fn editable_text_dispatches_all_edit_operations() {
    let (adapter, recorded) = make_field_adapter(Role::TextInput, false, false);
    let iface = EditableTextInterface::new(adapter.platform_node(NodeId(1)));

    assert!(call_insert(&iface, 4, " more!", 5));
    assert!(call_insert(&iface, 10, " end", -1));
    assert!(call_ii_bool(&iface, "DeleteText", 0, 4));
    assert!(call_ii_bool(&iface, "DeleteText", 5, -1));
    call_copy(&iface, 0, 4);
    assert!(call_ii_bool(&iface, "CutText", 0, 4));
    assert!(call_paste(&iface, 0));

    // Out-of-range, negative, and reversed offsets are rejected without dispatching.
    assert!(!call_insert(&iface, -1, "x", 1));
    assert!(!call_insert(&iface, 11, "x", 1));
    assert!(!call_ii_bool(&iface, "DeleteText", 6, 2));
    assert!(!call_ii_bool(&iface, "CutText", 0, 99));
    assert!(!call_paste(&iface, 11));
    call_copy(&iface, 8, 2);

    let edits: Vec<Option<ActionData>> = recorded
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            assert_eq!(r.action, Action::ReplaceSelectedText);
            assert_eq!(r.target_node, NodeId(1));
            r.data.clone()
        })
        .collect();
    assert_eq!(
        edits,
        vec![
            Some(ActionData::Edit(TextEdit::Insert(4, " more".into()))),
            Some(ActionData::Edit(TextEdit::Insert(10, " end".into()))),
            Some(ActionData::Edit(TextEdit::Delete(0, 4))),
            Some(ActionData::Edit(TextEdit::Delete(5, 10))),
            Some(ActionData::Edit(TextEdit::Copy(0, 4))),
            Some(ActionData::Edit(TextEdit::Cut(0, 4))),
            Some(ActionData::Edit(TextEdit::Paste(0))),
        ]
    );
}

#[test]
fn editable_text_respects_read_only_disabled_and_password() {
    // Read-only: copy is allowed, mutations return false.
    let (ro, ro_rec) = make_field_adapter(Role::TextInput, true, false);
    let ro_iface = EditableTextInterface::new(ro.platform_node(NodeId(1)));
    assert!(!call_insert(&ro_iface, 0, "x", 1));
    assert!(!call_ii_bool(&ro_iface, "DeleteText", 0, 2));
    assert!(!call_ii_bool(&ro_iface, "CutText", 0, 2));
    assert!(!call_paste(&ro_iface, 0));
    call_copy(&ro_iface, 0, 4);
    {
        let rec = ro_rec.lock().unwrap();
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0].data, Some(ActionData::Edit(TextEdit::Copy(0, 4))));
    }

    // Disabled and password fields refuse everything, including copy.
    for (role, disabled) in [(Role::TextInput, true), (Role::PasswordInput, false)] {
        let (adapter, rec) = make_field_adapter(role, false, disabled);
        let iface = EditableTextInterface::new(adapter.platform_node(NodeId(1)));
        assert!(!call_insert(&iface, 0, "x", 1));
        assert!(!call_ii_bool(&iface, "DeleteText", 0, 2));
        assert!(!call_ii_bool(&iface, "CutText", 0, 2));
        assert!(!call_paste(&iface, 0));
        call_copy(&iface, 0, 4);
        assert!(rec.lock().unwrap().is_empty(), "role={role:?} disabled={disabled}");
    }
}

#[test]
fn editable_text_supports_long_text_usv_offsets() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("a😀b");
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 0 },
        focus: TextPosition { node: NodeId(1), character_index: 0 },
    });
    field.add_action(Action::ReplaceSelectedText);
    let update = TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    };
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::new(Mutex::new(Vec::new()))),
        update,
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(RecordActions(Arc::clone(&recorded)))),
    );
    let iface = EditableTextInterface::new(adapter.platform_node(NodeId(1)));
    assert!(call_insert(&iface, 3, "!", 1));
    assert!(!call_insert(&iface, 4, "!", 1));
    assert!(call_ii_bool(&iface, "DeleteText", 1, -1));
    let rec = recorded.lock().unwrap();
    assert_eq!(rec.len(), 2);
    assert_eq!(rec[0].data, Some(ActionData::Edit(TextEdit::Insert(3, "!".into()))));
    assert_eq!(rec[1].data, Some(ActionData::Edit(TextEdit::Delete(1, 3))));
}

#[test]
fn set_application_name_updates_root_accessible_live() {
    let ctx = AppContext::new(Some(".foo-wrapped".to_owned()));
    let root = PlatformRoot::new(&ctx);
    assert_eq!(root.name().unwrap(), ".foo-wrapped");
    assert!(ctx.write().unwrap().set_name("Foo"));
    assert!(!ctx.write().unwrap().set_name("Foo"));
    assert_eq!(root.name().unwrap(), "Foo");

    // Public entry point updates the shared process root without spawning or blocking.
    let shared_root = PlatformRoot::new(get_or_init_app_context());
    set_application_name("Rune Test App");
    assert_eq!(shared_root.name().unwrap(), "Rune Test App");
    set_application_name("Rune Renamed App");
    assert_eq!(shared_root.name().unwrap(), "Rune Renamed App");
}
