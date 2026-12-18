//! Regression tests for Windows UIA properties and stale-range errors observed under NVDA 2026.3:
//! `MultilineTextInput` `AriaProperties`, stale `ITextRangeProvider` COM error returns, and the
//! opt-in `RUNE_UIA_CHROME_DOCUMENT` `UIA_FrameworkIdPropertyId` override.

#![allow(non_upper_case_globals)]

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, HResult, Variant};
use rune_win32::Win32::{
    System::Ole::SafeArrayDestroy,
    System::Variant::{VT_BSTR, VT_EMPTY, VT_I4},
    UI::Accessibility::*,
};

use crate::{
    A11yTree, ActionRequest, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::changes::AdapterChangeHandler;
use super::com::{IRawElementProviderSimple, ITextProvider, test_client};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::util::{element_not_available, framework_id_for, invalid_arg};

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>, toolkit_name: Option<&'static str>) -> Arc<Context> {
    let mut info = TreeInfo::new(NodeId(0));
    info.toolkit_name = toolkit_name;
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(info),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn prop_bstr(el: &ComPtr<IRawElementProviderSimple>, id: UIA_PROPERTY_ID) -> String {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR, "expected VT_BSTR for property {id}");
    // SAFETY: `vt() == VT_BSTR`; `ManuallyDrop` borrows `bstrVal` owned by `val`.
    let bstr = unsafe {
        ManuallyDrop::new(BStr::from_raw(
            val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal,
        ))
    };
    bstr.to_string_lossy()
}

fn prop_i32(el: &ComPtr<IRawElementProviderSimple>, id: UIA_PROPERTY_ID) -> i32 {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
    assert_eq!(val.vt(), VT_I4, "expected VT_I4 for property {id}");
    // SAFETY: `vt() == VT_I4`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.lVal }
}

fn text_run(s: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n
}

fn box_node(role: Role, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
    if !children.is_empty() {
        n.set_children(children);
    }
    n
}

#[test]
fn multiline_text_input_exposes_standard_uia_edit_and_aria_properties() {
    let mut multi = box_node(Role::MultilineTextInput, vec![]);
    multi.set_label("Prompt");
    let mut single = box_node(Role::TextInput, vec![]);
    single.set_label("Search");
    let root = box_node(Role::Window, vec![NodeId(1), NodeId(2)]);
    let ctx = make_context(
        vec![(NodeId(0), root), (NodeId(1), multi), (NodeId(2), single)],
        Some("Rune"),
    );

    let multi_el = ctx
        .get_or_create_platform_node(NodeId(1))
        .unwrap()
        .into_simple();
    assert_eq!(
        prop_i32(&multi_el, UIA_ControlTypePropertyId),
        UIA_EditControlTypeId
    );
    assert_eq!(prop_bstr(&multi_el, UIA_AriaRolePropertyId), "textbox");
    assert_eq!(
        prop_bstr(&multi_el, UIA_AriaPropertiesPropertyId),
        "multiline=true"
    );

    let single_el = ctx
        .get_or_create_platform_node(NodeId(2))
        .unwrap()
        .into_simple();
    assert_eq!(
        prop_i32(&single_el, UIA_ControlTypePropertyId),
        UIA_EditControlTypeId
    );
    assert_eq!(prop_bstr(&single_el, UIA_AriaRolePropertyId), "textbox");
    // SAFETY: in-process COM provider call in unit test.
    let single_ap =
        unsafe { test_client::get_property_value(&single_el, UIA_AriaPropertiesPropertyId) }
            .unwrap();
    assert_eq!(single_ap.vt(), VT_EMPTY);
}

#[test]
fn stale_range_returns_element_not_available_without_null_success() {
    let doc = box_node(Role::Document, vec![NodeId(2)]);
    let label = box_node(Role::Label, vec![NodeId(3)]);
    let root = box_node(Role::Window, vec![NodeId(1)]);
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), doc),
            (NodeId(2), label),
            (NodeId(3), text_run("hello")),
        ],
        Some("Rune"),
    );

    let doc_el = ctx
        .get_or_create_platform_node(NodeId(1))
        .unwrap()
        .into_simple();
    let child_el = ctx
        .get_or_create_platform_node(NodeId(2))
        .unwrap()
        .into_simple();
    // SAFETY: in-process COM provider calls in unit test.
    let tp: ComPtr<ITextProvider> = unsafe {
        test_client::get_pattern_provider(&doc_el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap()
    };
    // SAFETY: in-process COM provider call in unit test.
    let range = unsafe { test_client::document_range(&tp) }.unwrap();

    // While live, GetEnclosingElement returns a non-null provider and GetChildren returns a SAFEARRAY.
    let mut enc_out = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (range.vtbl().GetEnclosingElement)(range.as_raw(), &mut enc_out) }
        .ok()
        .unwrap();
    // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple` on `S_OK`.
    let _enc = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(enc_out) }
        .expect("live GetEnclosingElement must be non-null");
    let mut sa_out = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (range.vtbl().GetChildren)(range.as_raw(), &mut sa_out) }
        .ok()
        .unwrap();
    assert!(!sa_out.is_null());
    // SAFETY: `sa_out` is owned by this test.
    HResult(unsafe { SafeArrayDestroy(sa_out) }).ok().unwrap();

    let apply = |nodes: Vec<(NodeId, Node)>| {
        let update = TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        };
        let mut handler = AdapterChangeHandler::new(&ctx);
        let mut tree = ctx.write_tree();
        tree.apply_update(update, &mut handler);
        handler.finish(&tree);
    };

    // Remove only the child while keeping the document: RangeFromChild must return E_INVALIDARG.
    apply(vec![(NodeId(1), box_node(Role::Document, vec![]))]);
    let mut stale_child_rfc = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    let child_rfc_hr =
        unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), child_el.as_raw(), &mut stale_child_rfc) };
    assert_eq!(child_rfc_hr, invalid_arg());
    assert!(stale_child_rfc.is_null());

    // Remove the document subtree: stale range & provider calls fail cleanly (never S_OK + NULL).
    apply(vec![(NodeId(0), box_node(Role::Window, vec![]))]);

    let mut stale_enc = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    let enc_hr = unsafe { (range.vtbl().GetEnclosingElement)(range.as_raw(), &mut stale_enc) };
    assert_eq!(enc_hr, element_not_available());
    assert!(stale_enc.is_null());

    let mut stale_sa = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    let ch_hr = unsafe { (range.vtbl().GetChildren)(range.as_raw(), &mut stale_sa) };
    assert_eq!(ch_hr, element_not_available());
    assert!(stale_sa.is_null());

    let mut stale_rfc = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    let rfc_hr =
        unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), child_el.as_raw(), &mut stale_rfc) };
    assert_eq!(rfc_hr, element_not_available());
    assert!(stale_rfc.is_null());
}

#[test]
fn framework_id_defaults_to_toolkit_and_gates_chrome_to_document_subtrees() {
    let ctx = make_context(
        vec![
            (
                NodeId(0),
                box_node(
                    Role::Window,
                    vec![NodeId(1), NodeId(4), NodeId(5), NodeId(6)],
                ),
            ),
            (NodeId(1), box_node(Role::ScrollView, vec![NodeId(2)])),
            (NodeId(2), box_node(Role::Document, vec![NodeId(3)])),
            (NodeId(3), box_node(Role::Label, vec![])),
            (NodeId(4), box_node(Role::MultilineTextInput, vec![])),
            (NodeId(5), box_node(Role::Terminal, vec![])),
            (NodeId(6), box_node(Role::RootWebArea, vec![NodeId(7)])),
            (NodeId(7), box_node(Role::Label, vec![])),
        ],
        Some("Rune"),
    );

    let tree = ctx.read_tree();
    for raw in 0..=7 {
        let node = tree.node_by_id(NodeId(raw)).unwrap();
        assert_eq!(
            framework_id_for(&node, "Rune", false),
            "Rune",
            "node {raw} off"
        );
    }
    for raw in [0, 1, 4, 5] {
        let node = tree.node_by_id(NodeId(raw)).unwrap();
        assert_eq!(
            framework_id_for(&node, "Rune", true),
            "Rune",
            "node {raw} outside doc"
        );
    }
    for raw in [2, 3, 6, 7] {
        let node = tree.node_by_id(NodeId(raw)).unwrap();
        assert_eq!(
            framework_id_for(&node, "Rune", true),
            "Chrome",
            "node {raw} inside doc"
        );
    }
    drop(tree);

    if std::env::var_os("RUNE_UIA_CHROME_DOCUMENT").is_none() {
        let doc_el = ctx
            .get_or_create_platform_node(NodeId(2))
            .unwrap()
            .into_simple();
        assert_eq!(prop_bstr(&doc_el, UIA_FrameworkIdPropertyId), "Rune");
    }
}

#[test]
fn framework_id_stops_at_terminal_boundary_inside_document() {
    let ctx = make_context(
        vec![
            (NodeId(0), box_node(Role::Window, vec![NodeId(1)])),
            (
                NodeId(1),
                box_node(Role::Document, vec![NodeId(2), NodeId(3)]),
            ),
            (NodeId(2), box_node(Role::Label, vec![])),
            (NodeId(3), box_node(Role::Terminal, vec![NodeId(4)])),
            (NodeId(4), box_node(Role::Label, vec![NodeId(5)])),
            (NodeId(5), text_run("prompt")),
        ],
        Some("Rune"),
    );

    let tree = ctx.read_tree();
    let doc = tree.node_by_id(NodeId(1)).unwrap();
    let doc_child = tree.node_by_id(NodeId(2)).unwrap();
    let terminal = tree.node_by_id(NodeId(3)).unwrap();
    let terminal_child = tree.node_by_id(NodeId(4)).unwrap();
    let terminal_text = tree.node_by_id(NodeId(5)).unwrap();

    assert_eq!(framework_id_for(&doc, "Rune", true), "Chrome");
    assert_eq!(framework_id_for(&doc_child, "Rune", true), "Chrome");
    assert_eq!(framework_id_for(&terminal, "Rune", true), "Rune");
    assert_eq!(framework_id_for(&terminal_child, "Rune", true), "Rune");
    assert_eq!(framework_id_for(&terminal_text, "Rune", true), "Rune");
}
