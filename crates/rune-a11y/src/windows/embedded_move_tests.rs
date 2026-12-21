//! Regression tests for nested embedded-object traversal symmetry, collapsed-caret character
//! movement across embedded controls, and exact `i32::MIN` step accounting.

#![allow(non_upper_case_globals)]

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, Variant};
use rune_win32::Win32::{System::Variant::VT_BSTR, UI::Accessibility::*};

use crate::{
    A11yTree, ActionRequest, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::com::{IRawElementProviderSimple, ITextProvider, ITextRangeProvider, test_client};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};

struct DummyHandler;
impl ActionHandlerNoMut for DummyHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_ctx(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(DummyHandler), false)
}

fn box_n(role: Role, aid: &str, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(aid);
    n.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    if !children.is_empty() { n.set_children(children); }
    n
}

fn run_n(s: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n
}

fn tp_of(ctx: &Arc<Context>, id: u64) -> ComPtr<ITextProvider> {
    let el = ctx.get_or_create_platform_node(NodeId(id)).unwrap().into_simple();
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::get_pattern_provider(&el, UIA_TextPatternId).unwrap().unwrap().cast().unwrap() }
}

fn rfc(ctx: &Arc<Context>, tp: &ComPtr<ITextProvider>, id: u64) -> ComPtr<ITextRangeProvider> {
    let el = ctx.get_or_create_platform_node(NodeId(id)).unwrap().into_simple();
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), el.as_raw(), &mut raw) }.ok().unwrap();
    // SAFETY: owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
}

fn clone_r(r: &ComPtr<ITextRangeProvider>) -> ComPtr<ITextRangeProvider> {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Clone)(r.as_raw(), &mut raw) }.ok().unwrap();
    // SAFETY: owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
}

fn move_r(r: &ComPtr<ITextRangeProvider>, count: i32) -> i32 {
    let mut moved = 0i32;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Move)(r.as_raw(), TextUnit_Character, count, &mut moved) }.ok().unwrap();
    moved
}

fn cmp(
    a: &ComPtr<ITextRangeProvider>,
    ea: TextPatternRangeEndpoint,
    b: &ComPtr<ITextRangeProvider>,
    eb: TextPatternRangeEndpoint,
) -> i32 {
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_compare_endpoints(a, ea, b, eb) }.unwrap()
}

fn enclosing_aid(r: &ComPtr<ITextRangeProvider>) -> String {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().GetEnclosingElement)(r.as_raw(), &mut raw) }.ok().unwrap();
    // SAFETY: owned `IRawElementProviderSimple`.
    let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(raw) }.unwrap();
    // SAFETY: in-process COM call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(&el, UIA_AutomationIdPropertyId) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt() == VT_BSTR`.
    unsafe { ManuallyDrop::new(BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal)) }.to_string_lossy()
}

fn text_of(r: &ComPtr<ITextRangeProvider>) -> String {
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_get_text(r, -1) }.unwrap().to_string_lossy()
}

fn label_of(r: &ComPtr<ITextRangeProvider>) -> String {
    let t = text_of(r);
    if t == "\u{FFFC}" { format!("emb:{}", enclosing_aid(r)) } else { format!("txt:{t}") }
}

#[test]
fn nested_embedded_objects_traverse_in_exact_reverse_order() {
    // 1. Opaque textless Button(Image): Image is never visited forward or backward.
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("A")),
        (NodeId(4), box_n(Role::Button, "outer-btn", vec![NodeId(5)])),
        (NodeId(5), box_n(Role::Image, "inner-img", vec![])),
        (NodeId(6), box_n(Role::Paragraph, "p2", vec![NodeId(7)])),
        (NodeId(7), run_n("B")),
    ]);
    let tp = tp_of(&ctx, 1);
    let cur = rfc(&ctx, &tp, 2);
    let mut fwd = vec![label_of(&cur)];
    while move_r(&cur, 1) == 1 {
        let l = label_of(&cur);
        if l == "txt:" { break; }
        fwd.push(l);
    }
    assert_eq!(fwd, vec!["txt:A", "emb:outer-btn", "txt:B"]);

    let rev_cur = rfc(&ctx, &tp, 6);
    let mut bwd = vec![label_of(&rev_cur)];
    while move_r(&rev_cur, -1) == -1 {
        bwd.push(label_of(&rev_cur));
    }
    bwd.reverse();
    assert_eq!(bwd, fwd);

    // 2. Non-textless Button(TextRun("x"), Image): both directions visit "x" and Image symmetrically.
    let ctx2 = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(7)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("A")),
        (NodeId(4), box_n(Role::Button, "rich-btn", vec![NodeId(5), NodeId(6)])),
        (NodeId(5), run_n("x")),
        (NodeId(6), box_n(Role::Image, "badge", vec![])),
        (NodeId(7), box_n(Role::Paragraph, "p2", vec![NodeId(8)])),
        (NodeId(8), run_n("B")),
    ]);
    let tp2 = tp_of(&ctx2, 1);
    let cur2 = rfc(&ctx2, &tp2, 2);
    let mut fwd2 = vec![label_of(&cur2)];
    while move_r(&cur2, 1) == 1 {
        let l = label_of(&cur2);
        if l == "txt:" { break; }
        fwd2.push(l);
    }
    assert_eq!(fwd2, vec!["txt:A", "txt:x", "emb:badge", "txt:B"]);

    let rev2 = rfc(&ctx2, &tp2, 7);
    let mut bwd2 = vec![label_of(&rev2)];
    while move_r(&rev2, -1) == -1 {
        bwd2.push(label_of(&rev2));
    }
    bwd2.reverse();
    assert_eq!(bwd2, fwd2);
}

#[test]
fn collapsed_caret_moves_across_embedded_controls_and_preserves_i32_min() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(5), NodeId(6)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hi")),
        (NodeId(4), box_n(Role::Button, "btn1", vec![])),
        (NodeId(5), box_n(Role::Button, "btn2", vec![])),
        (NodeId(6), box_n(Role::Paragraph, "p2", vec![NodeId(7)])),
        (NodeId(7), run_n("Go")),
    ]);
    let tp = tp_of(&ctx, 1);
    let (r_a, r_b1, r_b2, r_b) = (rfc(&ctx, &tp, 2), rfc(&ctx, &tp, 4), rfc(&ctx, &tp, 5), rfc(&ctx, &tp, 6));

    // Collapsed caret at A.End (before btn1).
    let caret = clone_r(&r_a);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &caret, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &caret, TextPatternRangeEndpoint_End), 0);

    // +1 from A.End crosses btn1 to btn1.End; +1 crosses btn2 to btn2.End; +1 crosses 'G'.
    assert_eq!(move_r(&caret, 1), 1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b1, TextPatternRangeEndpoint_End), 0);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &caret, TextPatternRangeEndpoint_End), 0);
    assert_eq!(move_r(&caret, 1), 1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b2, TextPatternRangeEndpoint_End), 0);
    assert_eq!(move_r(&caret, 1), 1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_Start), 1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_End), -1);

    // -1 back to B.Start, -1 crosses btn2 to btn2.Start, -1 crosses btn1 to btn1.Start, -1 crosses 'i'.
    assert_eq!(move_r(&caret, -1), -1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(move_r(&caret, -1), -1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b2, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(move_r(&caret, -1), -1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_b1, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(move_r(&caret, -1), -1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_Start), 1);
    assert_eq!(cmp(&caret, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End), -1);

    // -1 directly from A.End lands before 'i'; +1 from btn1.Start returns to btn1.End.
    let from_end = clone_r(&r_a);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &from_end, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(move_r(&from_end, -1), -1);
    assert_eq!(cmp(&from_end, TextPatternRangeEndpoint_Start, &caret, TextPatternRangeEndpoint_Start), 0);

    // Exact signed conversion for `i32::MIN` without truncation.
    assert_eq!(super::embedded_move::signed_moved(i32::MIN.unsigned_abs(), i32::MIN), i32::MIN);
    assert_eq!(super::embedded_move::signed_moved(i32::MAX as u32, i32::MIN), -i32::MAX);
    assert_eq!(super::embedded_move::signed_moved(i32::MAX as u32, i32::MAX), i32::MAX);
    assert_eq!(super::embedded_move::signed_moved(0, i32::MIN), 0);
}
