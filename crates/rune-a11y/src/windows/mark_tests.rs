//! Unit tests for Windows UIA `Role::Mark` and `AnnotationType_Highlighted` text-range attributes.

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, HResult, Variant as ComVariant};
use rune_win32::Win32::{
    System::{
        Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VT_ARRAY, VT_BSTR, VT_EMPTY, VT_I4, VT_UNKNOWN},
    },
    UI::Accessibility::*,
};

use super::com::{ITextRangeProvider, test_client};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::text::PlatformRange;
use super::util::reserved_mixed_attribute_value;
use crate::{
    A11yTree, ActionRequest, Node, NodeId, Role, TextPosition, TextSelection, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
};

struct DummyActionHandler;
impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn read_annotation_ids(val: &ComVariant) -> Vec<i32> {
    assert_eq!(val.vt(), VT_ARRAY | VT_I4);
    // SAFETY: `vt()` was verified to be `VT_ARRAY | VT_I4`.
    let sa = unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.parray };
    assert!(!sa.is_null());
    let (mut lb, mut ub) = (0i32, -1i32);
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    HResult(unsafe { SafeArrayGetLBound(sa, 1, &mut lb) }).ok().unwrap();
    // SAFETY: `sa` is a 1D `VT_I4` SAFEARRAY owned by `val`.
    HResult(unsafe { SafeArrayGetUBound(sa, 1, &mut ub) }).ok().unwrap();
    let mut out = Vec::new();
    for i in lb..=ub {
        let mut item = 0i32;
        // SAFETY: `i` is in `[lb, ub]` and `item` matches `VT_I4`.
        HResult(unsafe { SafeArrayGetElement(sa, &i, ptr::from_mut(&mut item).cast()) }).ok().unwrap();
        out.push(item);
    }
    out
}

fn read_bstr(val: &ComVariant) -> String {
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt()` was verified to be `VT_BSTR`; `ManuallyDrop` avoids double-free.
    let b = unsafe { ManuallyDrop::new(BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal)) };
    b.to_string_lossy()
}

fn assert_mixed(val: &ComVariant) {
    assert_eq!(val.vt(), VT_UNKNOWN);
    let expected = reserved_mixed_attribute_value().unwrap();
    // SAFETY: `vt()` was verified to be `VT_UNKNOWN`.
    let got = unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.punkVal };
    assert_eq!(got, expected.as_raw());
}

#[test]
fn mark_role_and_highlighted_runs_expose_uia_semantics() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(20)]);

    let mut mark = Node::new(Role::Mark);
    mark.set_label("match");

    let mut para = Node::new(Role::Label);
    para.set_value("Hi world wrnog");
    para.set_children(vec![NodeId(10), NodeId(11), NodeId(12), NodeId(13)]);
    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_next_on_line(NodeId(11));
    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("world");
    r1.set_character_lengths(vec![1; 5]);
    r1.set_previous_on_line(NodeId(10));
    r1.set_next_on_line(NodeId(12));
    r1.set_is_highlighted();
    let mut r2 = Node::new(Role::TextRun);
    r2.set_value(" ");
    r2.set_character_lengths(vec![1]);
    r2.set_previous_on_line(NodeId(11));
    r2.set_next_on_line(NodeId(13));
    let mut r3 = Node::new(Role::TextRun);
    r3.set_value("wrnog");
    r3.set_character_lengths(vec![1; 5]);
    r3.set_previous_on_line(NodeId(12));
    r3.set_is_spelling_error();
    r3.set_is_highlighted();

    let mut lf = Node::new(Role::MultilineTextInput);
    lf.set_value("Hi world ok");
    lf.set_children(vec![NodeId(21)]);
    lf.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(20), character_index: 0 },
        focus: TextPosition { node: NodeId(20), character_index: 0 },
    });
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name("\x1frune-lines");
    lbox.set_author_id("99:0");
    lbox.set_children(vec![NodeId(22), NodeId(23)]);
    let (mut seg0, mut seg1) = (Node::new(Role::GenericContainer), Node::new(Role::GenericContainer));
    for (seg, span) in [(&mut seg0, "0:3"), (&mut seg1, "3:8")] {
        seg.set_class_name("\x1frune-line");
        seg.set_author_id(span);
    }
    seg0.set_next_on_line(NodeId(23));
    seg1.set_previous_on_line(NodeId(22));
    seg1.set_is_highlighted();

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), mark),
                (NodeId(2), para),
                (NodeId(10), r0),
                (NodeId(11), r1),
                (NodeId(12), r2),
                (NodeId(13), r3),
                (NodeId(20), lf),
                (NodeId(21), lbox),
                (NodeId(22), seg0),
                (NodeId(23), seg1),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let ctx = Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(DummyActionHandler), false);
    let weak = Arc::downgrade(&ctx);

    let sub_range = |a: usize, b: usize| -> ComPtr<ITextRangeProvider> {
        let guard = ctx.read_tree();
        let node = guard.node_by_id(NodeId(2)).unwrap();
        let start = node.text_position_from_global_utf16_index(a).unwrap();
        let end = node.text_position_from_global_utf16_index(b).unwrap();
        let mut r = start.to_degenerate_range();
        r.set_end(end);
        PlatformRange::new(&weak, r).into_com()
    };
    let long_range = |a: usize, b: usize| -> ComPtr<ITextRangeProvider> {
        PlatformRange::new_long(&weak, NodeId(20), a, b).into_com()
    };

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let mark_el = ctx.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
        let ct = test_client::get_property_value(&mark_el, UIA_ControlTypePropertyId).unwrap();
        assert_eq!(ct.vt(), VT_I4);
        assert_eq!(ct.as_raw().Anonymous.Anonymous.Anonymous.lVal, UIA_GroupControlTypeId);
        let aria = test_client::get_property_value(&mark_el, UIA_AriaRolePropertyId).unwrap();
        assert_eq!(read_bstr(&aria), "mark");
        let lct = test_client::get_property_value(&mark_el, UIA_LocalizedControlTypePropertyId).unwrap();
        assert_eq!(read_bstr(&lct), "highlight");

        let plain = test_client::range_get_attribute_value(&sub_range(0, 3), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(plain.vt(), VT_EMPTY);
        let hl = test_client::range_get_attribute_value(&sub_range(3, 8), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&hl), vec![AnnotationType_Highlighted]);
        let both = test_client::range_get_attribute_value(&sub_range(9, 14), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&both), vec![AnnotationType_SpellingError, AnnotationType_Highlighted]);
        let mixed = test_client::range_get_attribute_value(&sub_range(0, 8), UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&mixed);

        let l_plain = test_client::range_get_attribute_value(&long_range(0, 3), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(l_plain.vt(), VT_EMPTY);
        let l_hl = test_client::range_get_attribute_value(&long_range(3, 8), UIA_AnnotationTypesAttributeId).unwrap();
        assert_eq!(read_annotation_ids(&l_hl), vec![AnnotationType_Highlighted]);
        let l_mixed = test_client::range_get_attribute_value(&long_range(0, 8), UIA_AnnotationTypesAttributeId).unwrap();
        assert_mixed(&l_mixed);
    }
}
