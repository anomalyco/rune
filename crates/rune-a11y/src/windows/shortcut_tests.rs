//! Unit tests for Windows UIA `UIA_AcceleratorKeyPropertyId` exposure and change events.

#![allow(non_upper_case_globals)]

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, Variant as ComVariant};
use rune_win32::Win32::{
    System::Variant::{VT_BSTR, VT_EMPTY},
    UI::Accessibility::*,
};

use crate::{A11yTree, ActionRequest, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

use super::changes::AdapterChangeHandler;
use super::com::{IRawElementProviderSimple, test_client};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::util::QueuedEvent;

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
    let update = TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let tree = A11yTree::new(update, true);
    Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(DummyActionHandler), false)
}

fn apply_update(context: &Arc<Context>, nodes: Vec<(NodeId, Node)>) -> Vec<QueuedEvent> {
    let mut handler = AdapterChangeHandler::new(context);
    let mut tree = context.write_tree();
    let focus = tree.focus().map_or(NodeId(0), |n| n.id());
    tree.apply_update(
        TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus,
            kind: UpdateKind::Incremental,
        },
        &mut handler,
    );
    handler.finish(&tree);
    handler.queue
}

fn simple(context: &Arc<Context>, id: NodeId) -> ComPtr<IRawElementProviderSimple> {
    context.get_or_create_platform_node(id).unwrap().into_simple()
}

fn get_prop(context: &Arc<Context>, id: NodeId, prop: UIA_PROPERTY_ID) -> ComVariant {
    let el = simple(context, id);
    // SAFETY: `el` is a live in-process `IRawElementProviderSimple`.
    unsafe { test_client::get_property_value(&el, prop) }.unwrap()
}

fn as_bstr(v: &ComVariant) -> String {
    assert_eq!(v.vt(), VT_BSTR, "expected VT_BSTR");
    // SAFETY: `vt() == VT_BSTR`; `ManuallyDrop` borrows `bstrVal` owned by `v`.
    let bstr = unsafe {
        ManuallyDrop::new(BStr::from_raw(v.as_raw().Anonymous.Anonymous.Anonymous.bstrVal))
    };
    bstr.to_string_lossy()
}

#[test]
fn uia_accelerator_key_exposes_trims_skips_blank_and_emits_property_changed() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);

    let mut save = Node::new(Role::MenuItem);
    save.set_label("Save");
    save.set_keyboard_shortcut("Ctrl+S");

    let mut padded = Node::new(Role::Button);
    padded.set_label("Find");
    padded.set_keyboard_shortcut("  Ctrl+K  ");

    let mut blank = Node::new(Role::Button);
    blank.set_label("Blank");
    blank.set_keyboard_shortcut("   \t ");

    let mut plain = Node::new(Role::Button);
    plain.set_label("Plain");

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), save),
        (NodeId(2), padded),
        (NodeId(3), blank),
        (NodeId(4), plain),
    ]);

    assert_eq!(as_bstr(&get_prop(&ctx, NodeId(1), UIA_AcceleratorKeyPropertyId)), "Ctrl+S");
    assert_eq!(as_bstr(&get_prop(&ctx, NodeId(2), UIA_AcceleratorKeyPropertyId)), "Ctrl+K");
    assert_eq!(get_prop(&ctx, NodeId(3), UIA_AcceleratorKeyPropertyId).vt(), VT_EMPTY);
    assert_eq!(get_prop(&ctx, NodeId(4), UIA_AcceleratorKeyPropertyId).vt(), VT_EMPTY);

    let mut save_as = Node::new(Role::MenuItem);
    save_as.set_label("Save");
    save_as.set_keyboard_shortcut("Ctrl+Shift+S");
    let evs = apply_update(&ctx, vec![(NodeId(1), save_as)]);
    let (old_v, new_v) = evs
        .iter()
        .find_map(|e| match e {
            QueuedEvent::PropertyChanged { property_id, old_value, new_value, .. }
                if *property_id == UIA_AcceleratorKeyPropertyId => Some((old_value, new_value)),
            _ => None,
        })
        .expect("expected UIA_AcceleratorKeyPropertyId change");
    assert_eq!(as_bstr(old_v), "Ctrl+S");
    assert_eq!(as_bstr(new_v), "Ctrl+Shift+S");
    assert_eq!(as_bstr(&get_prop(&ctx, NodeId(1), UIA_AcceleratorKeyPropertyId)), "Ctrl+Shift+S");

    let mut save_blank = Node::new(Role::MenuItem);
    save_blank.set_label("Save");
    save_blank.set_keyboard_shortcut("   ");
    let evs_clear = apply_update(&ctx, vec![(NodeId(1), save_blank)]);
    let cleared = evs_clear
        .iter()
        .find_map(|e| match e {
            QueuedEvent::PropertyChanged { property_id, new_value, .. }
                if *property_id == UIA_AcceleratorKeyPropertyId => Some(new_value),
            _ => None,
        })
        .expect("expected UIA_AcceleratorKeyPropertyId clear");
    assert_eq!(cleared.vt(), VT_EMPTY);
    assert_eq!(get_prop(&ctx, NodeId(1), UIA_AcceleratorKeyPropertyId).vt(), VT_EMPTY);

    let mut plain_blank = Node::new(Role::Button);
    plain_blank.set_label("Plain");
    plain_blank.set_keyboard_shortcut("   ");
    let evs_noop = apply_update(&ctx, vec![(NodeId(4), plain_blank)]);
    assert!(
        !evs_noop.iter().any(|e| matches!(
            e,
            QueuedEvent::PropertyChanged { property_id, .. }
                if *property_id == UIA_AcceleratorKeyPropertyId
        )),
        "missing -> blank shortcut must not emit UIA_AcceleratorKeyPropertyId",
    );
}
