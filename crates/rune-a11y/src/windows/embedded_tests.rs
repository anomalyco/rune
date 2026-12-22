//! Regression tests for `State::Mixed` embedded-endpoint preservation, control-only document
//! containment, and leading/same-anchor sibling `Move(Character, ...)` traversal.

#![allow(non_upper_case_globals)]

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, HResult, Variant};
use rune_win32::Win32::{
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::VT_BSTR,
    },
    UI::Accessibility::*,
};

use crate::{
    A11yTree, Action, ActionRequest, HasPopup, Node, NodeId, Rect, Role, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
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
    Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(DummyHandler),
        false,
    )
}

fn box_n(role: Role, aid: &str, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(aid);
    n.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    if !children.is_empty() {
        n.set_children(children);
    }
    n
}

fn run_n(s: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n
}

fn tp_of(ctx: &Arc<Context>, id: u64) -> ComPtr<ITextProvider> {
    let el = ctx
        .get_or_create_platform_node(NodeId(id))
        .unwrap()
        .into_simple();
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::get_pattern_provider(&el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap()
    }
}

fn rfc(ctx: &Arc<Context>, tp: &ComPtr<ITextProvider>, id: u64) -> ComPtr<ITextRangeProvider> {
    let el = ctx
        .get_or_create_platform_node(NodeId(id))
        .unwrap()
        .into_simple();
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), el.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: `RangeFromChild` returned an owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
}

fn clone_r(r: &ComPtr<ITextRangeProvider>) -> ComPtr<ITextRangeProvider> {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Clone)(r.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: `Clone` returned an owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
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

fn text_of(r: &ComPtr<ITextRangeProvider>) -> String {
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_get_text(r, -1) }
        .unwrap()
        .to_string_lossy()
}

fn enclosing_aid(r: &ComPtr<ITextRangeProvider>) -> String {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().GetEnclosingElement)(r.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: owned `IRawElementProviderSimple`.
    let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(raw) }.unwrap();
    // SAFETY: in-process COM call in unit test.
    let val: Variant =
        unsafe { test_client::get_property_value(&el, UIA_AutomationIdPropertyId) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt() == VT_BSTR`.
    unsafe {
        ManuallyDrop::new(BStr::from_raw(
            val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal,
        ))
    }
    .to_string_lossy()
}

fn move_r(r: &ComPtr<ITextRangeProvider>, unit: TextUnit, count: i32) -> i32 {
    let mut moved = 0i32;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Move)(r.as_raw(), unit, count, &mut moved) }
        .ok()
        .unwrap();
    moved
}

#[test]
fn move_endpoint_by_range_preserves_embedded_identity_and_sibling_order() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(
                Role::Document,
                "doc",
                vec![NodeId(2), NodeId(4), NodeId(5), NodeId(6)],
            ),
        ),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "b1", vec![])),
        (NodeId(5), box_n(Role::Button, "b2", vec![])),
        (NodeId(6), box_n(Role::Paragraph, "p2", vec![NodeId(7)])),
        (NodeId(7), run_n("World")),
    ]);
    let tp = tp_of(&ctx, 1);
    let r_p1 = rfc(&ctx, &tp, 2);
    let r_b1 = rfc(&ctx, &tp, 4);
    let r_b2 = rfc(&ctx, &tp, 5);
    let r_p2 = rfc(&ctx, &tp, 6);

    let m1 = clone_r(&r_p1);
    let m2 = clone_r(&r_p1);
    // SAFETY: in-process COM calls in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &m1,
            TextPatternRangeEndpoint_End,
            &r_b1,
            TextPatternRangeEndpoint_End,
        )
        .unwrap();
        test_client::range_move_endpoint_by_range(
            &m2,
            TextPatternRangeEndpoint_End,
            &r_b2,
            TextPatternRangeEndpoint_End,
        )
        .unwrap();
    }
    assert_eq!(
        cmp(
            &m1,
            TextPatternRangeEndpoint_End,
            &r_b1,
            TextPatternRangeEndpoint_End
        ),
        0
    );
    assert_eq!(
        cmp(
            &m2,
            TextPatternRangeEndpoint_End,
            &r_b2,
            TextPatternRangeEndpoint_End
        ),
        0
    );
    assert_eq!(
        cmp(
            &m1,
            TextPatternRangeEndpoint_End,
            &m2,
            TextPatternRangeEndpoint_End
        ),
        -1
    );
    assert_eq!(
        cmp(
            &m2,
            TextPatternRangeEndpoint_End,
            &r_p2,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(text_of(&m1), "Hello");
}

#[test]
fn control_only_document_contains_all_embedded_controls_in_strict_order() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(Role::Document, "doc", vec![NodeId(2), NodeId(3)]),
        ),
        (NodeId(2), box_n(Role::Button, "b1", vec![])),
        (NodeId(3), box_n(Role::Button, "b2", vec![])),
    ]);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let b1 = rfc(&ctx, &tp, 2);
    let b2 = rfc(&ctx, &tp, 3);

    assert_eq!(
        cmp(
            &doc,
            TextPatternRangeEndpoint_Start,
            &b1,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b1,
            TextPatternRangeEndpoint_Start,
            &b1,
            TextPatternRangeEndpoint_End
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b1,
            TextPatternRangeEndpoint_End,
            &b2,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b2,
            TextPatternRangeEndpoint_Start,
            &b2,
            TextPatternRangeEndpoint_End
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b2,
            TextPatternRangeEndpoint_End,
            &doc,
            TextPatternRangeEndpoint_End
        ),
        -1
    );
    assert_eq!(
        cmp(
            &doc,
            TextPatternRangeEndpoint_Start,
            &doc,
            TextPatternRangeEndpoint_End
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b1,
            TextPatternRangeEndpoint_Start,
            &doc,
            TextPatternRangeEndpoint_Start
        ),
        1
    );
}

#[test]
fn leading_embedded_controls_move_strictly_forward_across_siblings_and_into_first_run() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(Role::Document, "doc", vec![NodeId(2), NodeId(3), NodeId(4)]),
        ),
        (NodeId(2), box_n(Role::Button, "b1", vec![])),
        (NodeId(3), box_n(Role::Button, "b2", vec![])),
        (NodeId(4), box_n(Role::Paragraph, "p1", vec![NodeId(5)])),
        (NodeId(5), run_n("Hi")),
    ]);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let b1 = rfc(&ctx, &tp, 2);
    let b2 = rfc(&ctx, &tp, 3);
    let p1 = rfc(&ctx, &tp, 4);

    assert_eq!(
        cmp(
            &doc,
            TextPatternRangeEndpoint_Start,
            &b1,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b1,
            TextPatternRangeEndpoint_End,
            &b2,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(
        cmp(
            &b2,
            TextPatternRangeEndpoint_End,
            &p1,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );
    assert_eq!(text_of(&doc), "Hi");

    let cur = clone_r(&b1);
    assert_eq!(move_r(&cur, TextUnit_Character, 1), 1);
    assert_eq!(enclosing_aid(&cur), "b2");
    assert_eq!(
        cmp(
            &b1,
            TextPatternRangeEndpoint_Start,
            &cur,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );

    assert_eq!(move_r(&cur, TextUnit_Character, 1), 1);
    assert_eq!(text_of(&cur), "H");
    assert_eq!(
        cmp(
            &b2,
            TextPatternRangeEndpoint_Start,
            &cur,
            TextPatternRangeEndpoint_Start
        ),
        -1
    );

    let back = clone_r(&b2);
    assert_eq!(move_r(&back, TextUnit_Character, -1), -1);
    assert_eq!(enclosing_aid(&back), "b1");
    assert_eq!(move_r(&back, TextUnit_Character, -1), 0);
}

#[test]
fn inline_link_owning_its_text_run_keeps_single_line_without_duplication() {
    let mut r0 = run_n("Here is a paragraph with a ");
    let mut r1 = run_n("Example Link");
    let mut r2 = run_n(" for inline link testing.");
    r0.set_next_on_line(NodeId(5));
    r1.set_previous_on_line(NodeId(3));
    r1.set_next_on_line(NodeId(6));
    r2.set_previous_on_line(NodeId(5));
    let mut link = box_n(Role::Link, "link-1", vec![NodeId(5)]);
    link.set_label("Example Link");
    link.set_url("https://example.com");
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2)])),
        (
            NodeId(2),
            box_n(Role::Label, "b2", vec![NodeId(3), NodeId(4), NodeId(6)]),
        ),
        (NodeId(3), r0),
        (NodeId(4), link),
        (NodeId(5), r1),
        (NodeId(6), r2),
    ]);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let r_link = rfc(&ctx, &tp, 4);
    assert_eq!(
        text_of(&doc),
        "Here is a paragraph with a Example Link for inline link testing."
    );
    assert_eq!(text_of(&r_link), "Example Link");
    assert_eq!(enclosing_aid(&r_link), "link-1");
    let line = clone_r(&r_link);
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(&line, TextUnit_Line) }.unwrap();
    assert_eq!(
        text_of(&line),
        "Here is a paragraph with a Example Link for inline link testing."
    );
    assert_eq!(enclosing_aid(&line), "b2");
}

#[test]
fn embedded_button_between_runs_preserves_preorder_and_transitivity() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(
                Role::Document,
                "doc",
                vec![NodeId(2), NodeId(4), NodeId(5), NodeId(7)],
            ),
        ),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "btn", vec![])),
        (NodeId(5), box_n(Role::Paragraph, "p2", vec![NodeId(6)])),
        (NodeId(6), run_n("World")),
        (NodeId(7), box_n(Role::Paragraph, "p3", vec![NodeId(8)])),
        (NodeId(8), run_n("Tail")),
    ]);
    let tp = tp_of(&ctx, 1);
    let p1 = rfc(&ctx, &tp, 2);
    let btn = rfc(&ctx, &tp, 4);
    let p2 = rfc(&ctx, &tp, 5);
    let p3 = rfc(&ctx, &tp, 7);

    let pts = [
        (&p1, TextPatternRangeEndpoint_Start),
        (&p1, TextPatternRangeEndpoint_End),
        (&btn, TextPatternRangeEndpoint_Start),
        (&btn, TextPatternRangeEndpoint_End),
        (&p2, TextPatternRangeEndpoint_Start),
        (&p2, TextPatternRangeEndpoint_End),
    ];
    for (i, (ra, ea)) in pts.iter().enumerate() {
        for (j, (rb, eb)) in pts.iter().enumerate() {
            let want = i.cmp(&j) as i32;
            assert_eq!(cmp(ra, *ea, rb, *eb), want, "pair ({i}, {j})");
        }
    }
    // Adjacent runs with no intervening embedded control still compare equal at the seam.
    assert_eq!(
        cmp(&p2, TextPatternRangeEndpoint_End, &p3, TextPatternRangeEndpoint_Start),
        0
    );
    assert_eq!(
        cmp(&p3, TextPatternRangeEndpoint_Start, &p2, TextPatternRangeEndpoint_End),
        0
    );
}

#[test]
fn trailing_embedded_button_follows_last_run_and_stays_inside_document_range() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Last")),
        (NodeId(4), box_n(Role::Button, "send", vec![])),
    ]);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let p1 = rfc(&ctx, &tp, 2);
    let send = rfc(&ctx, &tp, 4);

    assert_eq!(cmp(&doc, TextPatternRangeEndpoint_Start, &p1, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&p1, TextPatternRangeEndpoint_End, &send, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&send, TextPatternRangeEndpoint_Start, &p1, TextPatternRangeEndpoint_End), 1);
    assert_eq!(cmp(&send, TextPatternRangeEndpoint_Start, &send, TextPatternRangeEndpoint_End), -1);
    assert_eq!(cmp(&send, TextPatternRangeEndpoint_End, &doc, TextPatternRangeEndpoint_End), -1);
    assert_eq!(cmp(&doc, TextPatternRangeEndpoint_End, &send, TextPatternRangeEndpoint_End), 1);
    assert_eq!(text_of(&doc), "Last");

    let expanded = clone_r(&p1);
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(&expanded, TextUnit_Document) }.unwrap();
    assert_eq!(cmp(&send, TextPatternRangeEndpoint_End, &expanded, TextPatternRangeEndpoint_End), -1);
}

#[test]
fn embedded_multiline_text_input_is_non_collapsed_without_leaking_inner_runs() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(
                Role::Document,
                "doc",
                vec![NodeId(2), NodeId(4), NodeId(6), NodeId(8), NodeId(10)],
            ),
        ),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Before")),
        (NodeId(4), box_n(Role::MultilineTextInput, "prompt", vec![NodeId(5)])),
        (NodeId(5), run_n("draft inside input")),
        (NodeId(6), box_n(Role::Document, "nested-doc", vec![NodeId(7)])),
        (NodeId(7), run_n("nested")),
        (NodeId(8), box_n(Role::Terminal, "term", vec![NodeId(9)])),
        (NodeId(9), run_n("$ pwd")),
        (NodeId(10), box_n(Role::Paragraph, "p2", vec![NodeId(11)])),
        (NodeId(11), run_n("After")),
    ]);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let p1 = rfc(&ctx, &tp, 2);
    let prompt = rfc(&ctx, &tp, 4);
    let nested_doc = rfc(&ctx, &tp, 6);
    let term = rfc(&ctx, &tp, 8);
    let p2 = rfc(&ctx, &tp, 10);

    assert_eq!(text_of(&prompt), "");
    // Value-bearing embedded `TextInput` exposes its parent as enclosing and itself in `GetChildren`
    // so NVDA sets `isEmbedded = True` and reads `ValuePattern.Value`.
    assert_eq!(enclosing_aid(&prompt), "doc");
    assert_eq!(child_aids(&prompt), vec!["prompt"]);
    assert_eq!(cmp(&prompt, TextPatternRangeEndpoint_Start, &prompt, TextPatternRangeEndpoint_End), -1);
    assert_eq!(cmp(&p1, TextPatternRangeEndpoint_End, &prompt, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&prompt, TextPatternRangeEndpoint_End, &p2, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&p1, TextPatternRangeEndpoint_End, &p2, TextPatternRangeEndpoint_Start), -1);

    // Nested document/terminal boundaries remain degenerate and inner runs stay out of `doc`.
    assert_eq!(text_of(&nested_doc), "");
    assert_eq!(text_of(&term), "");
    let doc_text = text_of(&doc);
    assert!(!doc_text.contains("draft inside input"));
    assert!(!doc_text.contains("nested"));
    assert!(!doc_text.contains("$ pwd"));

    let inner_el = ctx.get_or_create_platform_node(NodeId(5)).unwrap().into_simple();
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    let hr = unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), inner_el.as_raw(), &mut raw) };
    assert!(hr.is_err());
    assert!(raw.is_null());
}

#[test]
fn expandable_buttons_keep_invoke_pattern_while_composite_roles_stay_non_invocable() {
    let mk = |role: Role, expanded: Option<bool>, popup: Option<HasPopup>| {
        let mut n = box_n(role, "x", vec![]);
        n.add_action(Action::Click);
        if let Some(exp) = expanded {
            n.set_expanded(exp);
        }
        if let Some(hp) = popup {
            n.set_has_popup(hp);
        }
        n
    };
    let ctx = make_ctx(vec![
        (
            NodeId(0),
            box_n(
                Role::Window,
                "win",
                vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)],
            ),
        ),
        (NodeId(1), mk(Role::Button, Some(false), None)),
        (NodeId(2), mk(Role::DefaultButton, None, Some(HasPopup::Menu))),
        (NodeId(3), mk(Role::ComboBox, Some(false), Some(HasPopup::Listbox))),
        (NodeId(4), mk(Role::EditableComboBox, Some(false), Some(HasPopup::Listbox))),
        (NodeId(5), mk(Role::TreeItem, Some(true), None)),
        (NodeId(6), mk(Role::MenuItem, None, Some(HasPopup::Menu))),
    ]);
    let has_pat = |id: u64, pat: i32| {
        let el = ctx.get_or_create_platform_node(NodeId(id)).unwrap().into_simple();
        // SAFETY: in-process COM call in unit test.
        unsafe { test_client::get_pattern_provider(&el, pat) }.unwrap().is_some()
    };
    for (id, want_invoke, label) in [
        (1, true, "Button expanded"),
        (2, true, "DefaultButton has_popup"),
        (3, false, "ComboBox"),
        (4, false, "EditableComboBox"),
        (5, false, "TreeItem"),
        (6, false, "MenuItem popup"),
    ] {
        assert_eq!(has_pat(id, UIA_InvokePatternId), want_invoke, "{label} InvokePattern");
        assert!(has_pat(id, UIA_ExpandCollapsePatternId), "{label} ExpandCollapsePattern");
    }
}

fn child_aids(r: &ComPtr<ITextRangeProvider>) -> Vec<String> {
    let mut sa: *mut SAFEARRAY = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().GetChildren)(r.as_raw(), &mut sa) }.ok().unwrap();
    assert!(!sa.is_null());
    let (mut lb, mut ub) = (0i32, -1i32);
    let mut out = Vec::new();
    // SAFETY: owned SAFEARRAY of `IRawElementProviderSimple` pointers.
    unsafe {
        HResult(SafeArrayGetLBound(sa, 1, &mut lb)).ok().unwrap();
        HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok().unwrap();
        for idx in lb..=ub {
            let mut raw: *mut core::ffi::c_void = ptr::null_mut();
            HResult(SafeArrayGetElement(sa, &idx, ptr::from_mut(&mut raw).cast())).ok().unwrap();
            let el = ComPtr::<IRawElementProviderSimple>::from_raw(raw).unwrap();
            let val: Variant = test_client::get_property_value(&el, UIA_AutomationIdPropertyId).unwrap();
            assert_eq!(val.vt(), VT_BSTR);
            out.push(
                ManuallyDrop::new(BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal))
                    .to_string_lossy(),
            );
        }
        HResult(SafeArrayDestroy(sa)).ok().unwrap();
    }
    out
}

#[test]
fn move_endpoint_by_range_round_trips_across_intervening_embedded_button() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(5), NodeId(7)]),
        ),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "btn", vec![])),
        (NodeId(5), box_n(Role::Paragraph, "p2", vec![NodeId(6)])),
        (NodeId(6), run_n("World")),
        (NodeId(7), box_n(Role::Paragraph, "p3", vec![NodeId(8)])),
        (NodeId(8), run_n("Tail")),
    ]);
    let tp = tp_of(&ctx, 1);
    let r_a = rfc(&ctx, &tp, 2);
    let r_btn = rfc(&ctx, &tp, 4);
    let r_b = rfc(&ctx, &tp, 5);
    let r_c = rfc(&ctx, &tp, 7);

    // Move B.Start to A.End across `btn`: Start must stay at A.End (not snap forward to B.Start).
    let b_ext = clone_r(&r_b);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &b_ext, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(cmp(&b_ext, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End), 0);
    assert_eq!(cmp(&b_ext, TextPatternRangeEndpoint_Start, &r_btn, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&b_ext, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_Start), -1);
    assert_eq!(cmp(&b_ext, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_End), 0);
    assert_eq!(text_of(&b_ext), "World");
    assert_eq!(enclosing_aid(&b_ext), "doc");
    assert_eq!(child_aids(&b_ext), vec!["btn", "p2"]);

    // Move A.End to B.Start across `btn`: End stays at B.Start and covers `btn`.
    let a_ext = clone_r(&r_a);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &a_ext, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_Start,
        ).unwrap();
    }
    assert_eq!(cmp(&a_ext, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(cmp(&a_ext, TextPatternRangeEndpoint_End, &r_btn, TextPatternRangeEndpoint_End), 1);
    assert_eq!(text_of(&a_ext), "Hello");
    assert_eq!(enclosing_aid(&a_ext), "doc");
    assert_eq!(child_aids(&a_ext), vec!["p1", "btn"]);

    // Degenerate seam across `btn` stays non-collapsed A.End..B.Start enclosing `btn`.
    let seam = clone_r(&r_b);
    // SAFETY: in-process COM calls in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &seam, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_Start,
        ).unwrap();
        test_client::range_move_endpoint_by_range(
            &seam, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(cmp(&seam, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End), 0);
    assert_eq!(cmp(&seam, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(cmp(&seam, TextPatternRangeEndpoint_Start, &seam, TextPatternRangeEndpoint_End), -1);
    assert_eq!(enclosing_aid(&seam), "btn");

    // Empty seam with NO intervening embedded control (p2..p3) still biases cleanly to C.Start.
    let c_ext = clone_r(&r_c);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &c_ext, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(cmp(&c_ext, TextPatternRangeEndpoint_Start, &r_b, TextPatternRangeEndpoint_End), 0);
    assert_eq!(cmp(&c_ext, TextPatternRangeEndpoint_Start, &r_c, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(enclosing_aid(&c_ext), "p3");
}

#[test]
fn control_only_and_edge_embedded_documents_report_children_and_enclosing_element() {
    // 1. Control-only document with single and multiple buttons (plus degenerate DocumentRange).
    let ctx_only = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(3)])),
        (NodeId(2), box_n(Role::Button, "b1", vec![])),
        (NodeId(3), box_n(Role::Button, "b2", vec![])),
    ]);
    let tp_only = tp_of(&ctx_only, 1);
    // SAFETY: in-process COM call in unit test.
    let doc_only = unsafe { test_client::document_range(&tp_only) }.unwrap();
    assert_eq!(enclosing_aid(&doc_only), "doc");
    assert_eq!(child_aids(&doc_only), vec!["b1", "b2"]);
    let deg = clone_r(&doc_only);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &deg, TextPatternRangeEndpoint_End, &doc_only, TextPatternRangeEndpoint_Start,
        ).unwrap();
    }
    assert_eq!(enclosing_aid(&deg), "doc");
    assert!(child_aids(&deg).is_empty());

    // 2. Single-button control-only document.
    let ctx_one = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2)])),
        (NodeId(2), box_n(Role::Button, "only", vec![])),
    ]);
    let tp_one = tp_of(&ctx_one, 1);
    // SAFETY: in-process COM call in unit test.
    let doc_one = unsafe { test_client::document_range(&tp_one) }.unwrap();
    assert_eq!(enclosing_aid(&doc_one), "doc");
    assert_eq!(child_aids(&doc_one), vec!["only"]);

    // 3. [paragraph, trailing button] and [leading button, paragraph].
    for (kids, want_children) in [
        (vec![NodeId(2), NodeId(4)], vec!["p1", "btn"]),
        (vec![NodeId(4), NodeId(2)], vec!["btn", "p1"]),
    ] {
        let ctx = make_ctx(vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::Document, "doc", kids)),
            (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
            (NodeId(3), run_n("Body")),
            (NodeId(4), box_n(Role::Button, "btn", vec![])),
        ]);
        let tp = tp_of(&ctx, 1);
        // SAFETY: in-process COM call in unit test.
        let doc = unsafe { test_client::document_range(&tp) }.unwrap();
        assert_eq!(enclosing_aid(&doc), "doc");
        assert_eq!(child_aids(&doc), want_children);
    }
}

fn move_ep_unit(r: &ComPtr<ITextRangeProvider>, ep: TextPatternRangeEndpoint, unit: TextUnit, count: i32) -> i32 {
    let mut moved = 0i32;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().MoveEndpointByUnit)(r.as_raw(), ep, unit, count, &mut moved) }.ok().unwrap();
    moved
}

#[test]
fn mixed_seam_expand_move_and_move_endpoint_preserve_embedded_button() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(5)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "btn", vec![])),
        (NodeId(5), box_n(Role::Paragraph, "p2", vec![NodeId(6)])),
        (NodeId(6), run_n("World")),
    ]);
    let tp = tp_of(&ctx, 1);
    let r_a = rfc(&ctx, &tp, 2);
    let r_b = rfc(&ctx, &tp, 5);
    let make_seam = || {
        let s = clone_r(&r_b);
        // SAFETY: in-process COM calls in unit test.
        unsafe {
            test_client::range_move_endpoint_by_range(
                &s, TextPatternRangeEndpoint_End, &r_b, TextPatternRangeEndpoint_Start,
            ).unwrap();
            test_client::range_move_endpoint_by_range(
                &s, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
            ).unwrap();
        }
        s
    };

    // ExpandToEnclosingUnit(Character) on A.End..B.Start covers `btn` (not "W").
    let exp = make_seam();
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(&exp, TextUnit_Character) }.unwrap();
    assert_eq!(text_of(&exp), "");
    assert_eq!(enclosing_aid(&exp), "btn");

    // Move(Character, +1) -> "W"; Move(Character, -1) -> "o".
    let fwd = make_seam();
    assert_eq!(move_r(&fwd, TextUnit_Character, 1), 1);
    assert_eq!(text_of(&fwd), "W");
    let back = make_seam();
    assert_eq!(move_r(&back, TextUnit_Character, -1), -1);
    assert_eq!(text_of(&back), "o");

    // MoveEndpointByUnit(Character, ±1) from both ends preserves `btn` step.
    let s_fwd = make_seam();
    assert_eq!(move_ep_unit(&s_fwd, TextPatternRangeEndpoint_Start, TextUnit_Character, 1), 1);
    assert_eq!(move_ep_unit(&s_fwd, TextPatternRangeEndpoint_Start, TextUnit_Character, -1), -1);
    let s_back = make_seam();
    assert_eq!(move_ep_unit(&s_back, TextPatternRangeEndpoint_Start, TextUnit_Character, -1), -1);
    assert_eq!(text_of(&s_back), "o");
    let e_back = make_seam();
    assert_eq!(move_ep_unit(&e_back, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert_eq!(move_ep_unit(&e_back, TextPatternRangeEndpoint_End, TextUnit_Character, 1), 1);
    let e_fwd = make_seam();
    assert_eq!(move_ep_unit(&e_fwd, TextPatternRangeEndpoint_End, TextUnit_Character, 1), 1);
    assert_eq!(text_of(&e_fwd), "W");
    assert_eq!(cmp(&e_fwd, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End), 0);
}

#[test]
fn get_children_includes_paragraph_when_range_covers_its_trailing_embedded_button() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(5)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3), NodeId(4)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "btn", vec![])),
        (NodeId(5), box_n(Role::Paragraph, "p2", vec![NodeId(6)])),
        (NodeId(6), run_n("World")),
    ]);
    let tp = tp_of(&ctx, 1);
    // `p1` itself spans through its trailing `btn`; start at `TextRun("Hello")`'s end so `span`
    // covers `p1`'s trailing `btn` plus `p2`.
    let r_a = rfc(&ctx, &tp, 3);
    let r_b = rfc(&ctx, &tp, 5);
    let span = clone_r(&r_b);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &span, TextPatternRangeEndpoint_Start, &r_a, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    assert_eq!(enclosing_aid(&span), "doc");
    assert_eq!(child_aids(&span), vec!["p1", "p2"]);
}

#[test]
fn character_steps_match_repeated_single_steps_across_embedded_runs_and_boundaries() {
    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(5), NodeId(6)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Hello")),
        (NodeId(4), box_n(Role::Button, "btn1", vec![])),
        (NodeId(5), box_n(Role::Button, "btn2", vec![])),
        (NodeId(6), box_n(Role::Paragraph, "p2", vec![NodeId(7)])),
        (NodeId(7), run_n("World")),
    ]);
    let tp = tp_of(&ctx, 1);
    let (r_a, r_b1, r_b2, r_b) = (rfc(&ctx, &tp, 2), rfc(&ctx, &tp, 4), rfc(&ctx, &tp, 5), rfc(&ctx, &tp, 6));
    let same = |x: &ComPtr<ITextRangeProvider>, y: &ComPtr<ITextRangeProvider>| {
        // SAFETY: in-process COM call in unit test.
        unsafe { test_client::range_compare(x, y) }.unwrap()
    };

    // Move(Character, +2) from btn1 matches two +1 calls; -2 from B.Start matches two -1 calls.
    let (m2, m1) = (clone_r(&r_b1), clone_r(&r_b1));
    assert_eq!(move_r(&m2, TextUnit_Character, 2), 2);
    assert_eq!((move_r(&m1, TextUnit_Character, 1), move_r(&m1, TextUnit_Character, 1)), (1, 1));
    assert!(same(&m2, &m1));
    assert_eq!(text_of(&m2), "W");
    let (b2_a, b2_b) = (clone_r(&r_b), clone_r(&r_b));
    assert_eq!(move_r(&b2_a, TextUnit_Character, -2), -2);
    assert_eq!((move_r(&b2_b, TextUnit_Character, -1), move_r(&b2_b, TextUnit_Character, -1)), (-1, -1));
    assert!(same(&b2_a, &b2_b));
    assert_eq!(enclosing_aid(&b2_a), "btn1");

    // MoveEndpointByUnit(Character, ±2) matches two ±1 steps (including single_embedded btn1/btn2).
    let (e2, e1) = (clone_r(&r_b1), clone_r(&r_b1));
    assert_eq!(move_ep_unit(&e2, TextPatternRangeEndpoint_Start, TextUnit_Character, 2), 2);
    assert_eq!(move_ep_unit(&e1, TextPatternRangeEndpoint_Start, TextUnit_Character, 1), 1);
    assert_eq!(move_ep_unit(&e1, TextPatternRangeEndpoint_Start, TextUnit_Character, 1), 1);
    assert!(same(&e2, &e1));
    assert_eq!(enclosing_aid(&e2), "btn2");
    let (r2, r1) = (clone_r(&r_b2), clone_r(&r_b2));
    assert_eq!(move_ep_unit(&r2, TextPatternRangeEndpoint_End, TextUnit_Character, -2), -2);
    assert_eq!(move_ep_unit(&r1, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert_eq!(move_ep_unit(&r1, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert!(same(&r2, &r1));
    assert_eq!(enclosing_aid(&r2), "btn1");

    // Same-range State::Runs <-> State::Mixed round-trip: o -> btn1 -> btn2 -> W -> btn2 -> btn1 -> o.
    let cur = clone_r(&r_a);
    assert_eq!(move_r(&cur, TextUnit_Character, 4), 4);
    assert_eq!(text_of(&cur), "o");
    assert_eq!(move_r(&cur, TextUnit_Character, 1), 1);
    assert_eq!(enclosing_aid(&cur), "btn1");
    assert_eq!(move_r(&cur, TextUnit_Character, 1), 1);
    assert_eq!(enclosing_aid(&cur), "btn2");
    assert_eq!(move_r(&cur, TextUnit_Character, 1), 1);
    assert_eq!(text_of(&cur), "W");
    assert_eq!(move_r(&cur, TextUnit_Character, -1), -1);
    assert_eq!(enclosing_aid(&cur), "btn2");
    assert_eq!(move_r(&cur, TextUnit_Character, -1), -1);
    assert_eq!(enclosing_aid(&cur), "btn1");
    assert_eq!(move_r(&cur, TextUnit_Character, -1), -1);
    assert_eq!(text_of(&cur), "o");

    // MoveEndpointByUnit chained forward and back across btn1/btn2 on the same range.
    let ep_r = clone_r(&cur);
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, 1), 1);
    assert_eq!(cmp(&ep_r, TextPatternRangeEndpoint_End, &r_b1, TextPatternRangeEndpoint_End), 0);
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, 1), 1);
    assert_eq!(cmp(&ep_r, TextPatternRangeEndpoint_End, &r_b2, TextPatternRangeEndpoint_End), 0);
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, 1), 1);
    assert_eq!(text_of(&ep_r), "o\nW");
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert_eq!(cmp(&ep_r, TextPatternRangeEndpoint_End, &r_b2, TextPatternRangeEndpoint_Start), 0);
    assert_eq!(move_ep_unit(&ep_r, TextPatternRangeEndpoint_End, TextUnit_Character, -1), -1);
    assert_eq!(cmp(&ep_r, TextPatternRangeEndpoint_End, &r_b1, TextPatternRangeEndpoint_Start), 0);
}

#[test]
fn mixed_expand_reanchors_stale_end_while_document_is_alive_and_fails_when_removed() {
    use super::changes::AdapterChangeHandler;
    use super::util::element_not_available;

    let ctx = make_ctx(vec![
        (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4)])),
        (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), run_n("Keep")),
        (NodeId(4), box_n(Role::Button, "gone", vec![])),
    ]);
    let tp = tp_of(&ctx, 1);
    let r = rfc(&ctx, &tp, 2);
    let r_btn = rfc(&ctx, &tp, 4);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &r, TextPatternRangeEndpoint_End, &r_btn, TextPatternRangeEndpoint_End,
        ).unwrap();
    }
    let mut handler = AdapterChangeHandler::new(&ctx);
    ctx.write_tree().apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), box_n(Role::Document, "doc", vec![NodeId(2)]))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut handler,
    );
    // Owning Document is alive: re-anchors instead of returning UIA_E_ELEMENTNOTAVAILABLE (NVDA).
    // SAFETY: in-process COM call in unit test.
    assert_eq!(unsafe { (r.vtbl().ExpandToEnclosingUnit)(r.as_raw(), TextUnit_Character) }, HResult::S_OK);
    assert_eq!(text_of(&r), "K");
    ctx.write_tree().apply_update(TreeUpdate { nodes: vec![(NodeId(0), box_n(Role::Window, "win", vec![]))], tree: None, tree_id: TreeId::ROOT, focus: NodeId(0), kind: UpdateKind::Incremental }, &mut handler);
    // SAFETY: in-process COM call in unit test.
    assert_eq!(unsafe { (r.vtbl().ExpandToEnclosingUnit)(r.as_raw(), TextUnit_Character) }, element_not_available());
}
