//! Regression tests for Windows UIA properties and stale-range errors observed under NVDA 2026.3:
//! `MultilineTextInput` `AriaProperties`, stale `ITextRangeProvider` COM error returns, and the
//! default-on `RUNE_UIA_CHROME_DOCUMENT` `UIA_FrameworkIdPropertyId` override (opt-out via `0`).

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
use super::util::{
    element_not_available, framework_id_for, invalid_arg, parse_chrome_document_env,
};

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
fn framework_id_defaults_to_chrome_for_document_subtrees_and_honors_opt_out() {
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
        let fw = |raw| {
            let el = ctx
                .get_or_create_platform_node(NodeId(raw))
                .unwrap()
                .into_simple();
            prop_bstr(&el, UIA_FrameworkIdPropertyId)
        };
        assert_eq!(fw(0), "Rune");
        assert_eq!(fw(4), "Rune");
        assert_eq!(fw(5), "Rune");
        assert_eq!(fw(2), "Chrome");
        assert_eq!(fw(6), "Chrome");
    }

    assert!(parse_chrome_document_env(None));
    for on in ["", "  ", "1", "true", "TRUE", " yes ", "on"] {
        assert!(
            parse_chrome_document_env(Some(on.as_ref())),
            "expected on for {on:?}"
        );
    }
    for off in [
        "0", " 0 ", "false", "FALSE", "False", " false ", "no", "No", "off", " OFF ",
    ] {
        assert!(
            !parse_chrome_document_env(Some(off.as_ref())),
            "expected off for {off:?}"
        );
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

#[test]
fn uia_document_exposes_distant_offscreen_rows_as_offscreen_and_preserves_scroll_view_buffer() {
    use core::ffi::c_void;
    use rune_core::com::IUnknown;
    use rune_win32::Win32::System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::VT_BOOL,
    };

    use crate::Action;

    use super::com::ITextRangeProvider;

    let prop_bool = |el: &ComPtr<IRawElementProviderSimple>, id: UIA_PROPERTY_ID| -> bool {
        // SAFETY: in-process COM provider call in unit test.
        let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
        assert_eq!(val.vt(), VT_BOOL, "expected VT_BOOL for property {id}");
        // SAFETY: `vt() == VT_BOOL`.
        unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0 }
    };

    let nav_child_ids = |ctx: &Arc<Context>, parent: NodeId| -> Vec<String> {
        let mut out = Vec::new();
        let frag = ctx
            .get_or_create_platform_node(parent)
            .unwrap()
            .into_fragment();
        // SAFETY: in-process COM provider call in unit test.
        let mut cur =
            unsafe { test_client::navigate(&frag, NavigateDirection_FirstChild) }.unwrap();
        while let Some(node) = cur {
            let simple: ComPtr<IRawElementProviderSimple> = node.cast().unwrap();
            out.push(prop_bstr(&simple, UIA_AutomationIdPropertyId));
            // SAFETY: in-process COM provider call in unit test.
            cur = unsafe { test_client::navigate(&node, NavigateDirection_NextSibling) }.unwrap();
        }
        out
    };

    let unpack_unknowns = |sa: *mut SAFEARRAY| -> Vec<ComPtr<IUnknown>> {
        assert!(!sa.is_null(), "SAFEARRAY must not be null");
        let mut items = Vec::new();
        // SAFETY: `sa` is an owned 1D `VT_UNKNOWN` SAFEARRAY returned by our UIA provider.
        let res = unsafe {
            let (mut lb, mut ub) = (0i32, -1i32);
            let read = HResult(SafeArrayGetLBound(sa, 1, &mut lb))
                .ok()
                .and_then(|()| HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok())
                .and_then(|()| {
                    for i in lb..=ub {
                        let mut raw: *mut c_void = ptr::null_mut();
                        HResult(SafeArrayGetElement(sa, &i, ptr::from_mut(&mut raw).cast()))
                            .ok()?;
                        items.push(ComPtr::<IUnknown>::from_raw(raw).expect("non-null element"));
                    }
                    Ok(())
                });
            let destroy = HResult(SafeArrayDestroy(sa)).ok();
            read.and(destroy)
        };
        res.expect("unpack SAFEARRAY");
        items
    };

    let add_rows = |nodes: &mut Vec<(NodeId, Node)>,
                    base: u64,
                    text_base: Option<u64>,
                    prefix: &str|
     -> Vec<NodeId> {
        let ys = [
            (-40.0, -20.0),
            (-20.0, 0.0),
            (0.0, 20.0),
            (20.0, 40.0),
            (40.0, 60.0),
        ];
        let mut ids = Vec::with_capacity(5);
        for (idx, (y0, y1)) in ys.into_iter().enumerate() {
            let id = NodeId(base + idx as u64);
            let rect = Rect::new(0.0, y0, 200.0, y1);
            let mut row = Node::new(Role::Paragraph);
            row.set_author_id(format!("{prefix}{idx}"));
            row.set_bounds(rect);
            row.add_action(Action::ScrollIntoView);
            if let Some(tb) = text_base {
                let tid = NodeId(tb + idx as u64);
                let mut run = text_run(&format!("R{idx}"));
                run.set_bounds(rect);
                row.set_children(vec![tid]);
                nodes.push((tid, run));
            }
            nodes.push((id, row));
            ids.push(id);
        }
        ids
    };

    let mut nodes = Vec::new();
    let doc_rows = add_rows(&mut nodes, 10, Some(20), "r");
    let mut doc = Node::new(Role::Document);
    doc.set_author_id("doc");
    doc.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    doc.set_clips_children();
    doc.set_children(doc_rows.clone());

    let nested_rows = add_rows(&mut nodes, 30, None, "d");
    let mut inner_scroll = Node::new(Role::ScrollView);
    inner_scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    inner_scroll.set_clips_children();
    inner_scroll.set_children(nested_rows);
    let mut outer_doc = Node::new(Role::Document);
    outer_doc.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    outer_doc.set_children(vec![NodeId(3)]);

    let plain_rows = add_rows(&mut nodes, 40, None, "s");
    let mut plain_scroll = Node::new(Role::ScrollView);
    plain_scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    plain_scroll.set_clips_children();
    plain_scroll.set_children(plain_rows);

    let term_rows = add_rows(&mut nodes, 50, None, "k");
    let mut term_scroll = Node::new(Role::ScrollView);
    term_scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    term_scroll.set_clips_children();
    term_scroll.set_children(term_rows);
    let mut term = Node::new(Role::Terminal);
    term.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    term.set_children(vec![NodeId(7)]);
    let mut term_doc = Node::new(Role::Document);
    term_doc.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));
    term_doc.set_children(vec![NodeId(6)]);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(4), NodeId(5)]);
    nodes.extend([
        (NodeId(0), root),
        (NodeId(1), doc),
        (NodeId(2), outer_doc),
        (NodeId(3), inner_scroll),
        (NodeId(4), plain_scroll),
        (NodeId(5), term_doc),
        (NodeId(6), term),
        (NodeId(7), term_scroll),
    ]);

    let ctx = make_context(nodes, Some("Rune"));
    assert_eq!(
        nav_child_ids(&ctx, NodeId(1)),
        vec!["r0", "r1", "r2", "r3", "r4"]
    );
    assert_eq!(
        nav_child_ids(&ctx, NodeId(3)),
        vec!["d0", "d1", "d2", "d3", "d4"]
    );
    assert_eq!(nav_child_ids(&ctx, NodeId(4)), vec!["s1", "s2", "s3"]);
    assert_eq!(nav_child_ids(&ctx, NodeId(7)), vec!["k1", "k2", "k3"]);

    for (idx, &id) in doc_rows.iter().enumerate() {
        let el = ctx.get_or_create_platform_node(id).unwrap().into_simple();
        assert!(
            prop_bool(&el, UIA_IsContentElementPropertyId),
            "r{idx} content"
        );
        assert!(
            prop_bool(&el, UIA_IsControlElementPropertyId),
            "r{idx} control"
        );
        assert_eq!(
            prop_bool(&el, UIA_IsOffscreenPropertyId),
            idx != 2,
            "r{idx} offscreen"
        );
        // SAFETY: in-process COM provider call in unit test.
        let scroll_item =
            unsafe { test_client::get_pattern_provider(&el, UIA_ScrollItemPatternId) }.unwrap();
        assert!(scroll_item.is_some(), "r{idx} keeps ScrollItemPattern");
    }

    let doc_el = ctx
        .get_or_create_platform_node(NodeId(1))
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
    let doc_range = unsafe { test_client::document_range(&tp) }.unwrap();
    // SAFETY: in-process COM provider call in unit test.
    let full_text = unsafe { test_client::range_get_text(&doc_range, -1) }
        .unwrap()
        .to_string_lossy();
    assert_eq!(full_text, "R0\nR1\nR2\nR3\nR4");

    let mut children_sa = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (doc_range.vtbl().GetChildren)(doc_range.as_raw(), &mut children_sa) }
        .ok()
        .unwrap();
    let child_ids: Vec<String> = unpack_unknowns(children_sa)
        .into_iter()
        .map(|u| {
            prop_bstr(
                &u.cast::<IRawElementProviderSimple>().unwrap(),
                UIA_AutomationIdPropertyId,
            )
        })
        .collect();
    assert_eq!(child_ids, vec!["r0", "r1", "r2", "r3", "r4"]);

    let r0_el = ctx
        .get_or_create_platform_node(NodeId(10))
        .unwrap()
        .into_simple();
    let mut r0_range_raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), r0_el.as_raw(), &mut r0_range_raw) }
        .ok()
        .unwrap();
    // SAFETY: `RangeFromChild` returned an owned `ITextRangeProvider`.
    let r0_range = unsafe { ComPtr::<ITextRangeProvider>::from_raw(r0_range_raw) }.unwrap();
    let mut enclosing_raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (r0_range.vtbl().GetEnclosingElement)(r0_range.as_raw(), &mut enclosing_raw) }
        .ok()
        .unwrap();
    // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple`.
    let enclosing =
        unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(enclosing_raw) }.unwrap();
    assert_eq!(prop_bstr(&enclosing, UIA_AutomationIdPropertyId), "r0");

    let mut vis_sa = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (tp.vtbl().GetVisibleRanges)(tp.as_raw(), &mut vis_sa) }
        .ok()
        .unwrap();
    let vis_texts: Vec<String> = unpack_unknowns(vis_sa)
        .into_iter()
        .map(|u| {
            let r: ComPtr<ITextRangeProvider> = u.cast().unwrap();
            // SAFETY: in-process COM provider call in unit test.
            unsafe { test_client::range_get_text(&r, -1) }
                .unwrap()
                .to_string_lossy()
        })
        .collect();
    assert_eq!(vis_texts, vec!["R2"]);
}

#[test]
fn document_and_terminal_omit_value_pattern_while_single_line_input_and_link_keep_it() {
    let mut doc = box_node(Role::Document, vec![NodeId(2)]);
    doc.set_label("A11y 25-Turn Benchmark — Timeline");
    let p = box_node(Role::Paragraph, vec![NodeId(3)]);
    let run = text_run("Prompt 1 of 25: giant body text");

    let web = box_node(Role::RootWebArea, vec![NodeId(5)]);
    let web_run = text_run("Web content");

    let term = box_node(Role::Terminal, vec![NodeId(7)]);
    let term_run = text_run("$ ls");

    let mut input = box_node(Role::TextInput, vec![NodeId(9)]);
    input.set_label("Search");
    let input_run = text_run("hello");

    let mut link = box_node(Role::Link, vec![]);
    link.set_label("Example Link");
    link.set_url("https://example.com");

    let root = box_node(
        Role::Window,
        vec![NodeId(1), NodeId(4), NodeId(6), NodeId(8), NodeId(10)],
    );
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), doc),
            (NodeId(2), p),
            (NodeId(3), run),
            (NodeId(4), web),
            (NodeId(5), web_run),
            (NodeId(6), term),
            (NodeId(7), term_run),
            (NodeId(8), input),
            (NodeId(9), input_run),
            (NodeId(10), link),
        ],
        Some("Rune"),
    );

    for (raw, label) in [(1, "Document"), (4, "RootWebArea"), (6, "Terminal")] {
        let el = ctx
            .get_or_create_platform_node(NodeId(raw))
            .unwrap()
            .into_simple();
        // SAFETY: in-process COM provider call in unit test.
        let vp = unsafe { test_client::get_pattern_provider(&el, UIA_ValuePatternId) }.unwrap();
        assert!(vp.is_none(), "{label} must not expose ValuePattern");
        let direct: ComPtr<super::com::IValueProvider> = el.cast().unwrap();
        let (mut bstr_out, mut ro_out, ok_w) = (ptr::null(), 0i32, [b'x' as u16, 0]);
        // SAFETY: in-process COM provider calls in unit test.
        unsafe {
            assert_eq!(
                (direct.vtbl().Value)(direct.as_raw(), &mut bstr_out),
                super::util::not_supported(),
                "{label} direct Value"
            );
            assert_eq!(
                (direct.vtbl().IsReadOnly)(direct.as_raw(), &mut ro_out),
                super::util::not_supported(),
                "{label} direct IsReadOnly"
            );
            assert_eq!(
                test_client::value_set_value(&direct, ok_w.as_ptr()),
                Err(super::util::not_supported()),
                "{label} direct SetValue"
            );
        }
        // SAFETY: in-process COM provider call in unit test.
        let tp = unsafe { test_client::get_pattern_provider(&el, UIA_TextPatternId) }.unwrap();
        assert!(tp.is_some(), "{label} must keep TextPattern");
    }
    let doc_el = ctx
        .get_or_create_platform_node(NodeId(1))
        .unwrap()
        .into_simple();
    assert_eq!(
        prop_bstr(&doc_el, UIA_NamePropertyId),
        "A11y 25-Turn Benchmark — Timeline"
    );

    for (raw, label) in [(8, "TextInput"), (10, "Link")] {
        let el = ctx
            .get_or_create_platform_node(NodeId(raw))
            .unwrap()
            .into_simple();
        // SAFETY: in-process COM provider call in unit test.
        let vp = unsafe { test_client::get_pattern_provider(&el, UIA_ValuePatternId) }.unwrap();
        assert!(vp.is_some(), "{label} must keep ValuePattern");
    }
}

#[test]
fn browse_mode_range_from_child_for_textless_link_and_button_is_non_collapsed() {
    use rune_win32::Win32::System::Ole::{SafeArrayGetLBound, SafeArrayGetUBound};

    use super::com::ITextRangeProvider;

    let mut doc = box_node(Role::Document, vec![NodeId(2), NodeId(5), NodeId(7)]);
    doc.set_author_id("doc");

    // Paragraph with a text run and a sibling textless inline hyperlink (matching rune-runtime-a11y).
    let mut b2 = box_node(Role::Label, vec![NodeId(3), NodeId(4)]);
    b2.set_author_id("b2");
    let b2_run = text_run("See Example Link here.");
    let mut link = box_node(Role::Link, vec![]);
    link.set_author_id("link-1");
    link.set_label("Example Link");
    link.set_url("https://example.com");

    // Two consecutive textless icon-only buttons at the same insertion point (Copy / Fork).
    let mut copy_btn = box_node(Role::Button, vec![]);
    copy_btn.set_author_id("copy-1");
    copy_btn.set_label("Copy message (1)");
    let mut fork_btn = box_node(Role::Button, vec![]);
    fork_btn.set_author_id("fork-1");
    fork_btn.set_label("Fork from here (1)");

    let mut next_p = box_node(Role::Paragraph, vec![NodeId(8)]);
    next_p.set_author_id("next");
    let next_run = text_run("Next line");

    let footer = box_node(Role::Group, vec![NodeId(6), NodeId(9)]);
    let root = box_node(Role::Window, vec![NodeId(1)]);
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), doc),
            (NodeId(2), b2),
            (NodeId(3), b2_run),
            (NodeId(4), link),
            (NodeId(5), footer),
            (NodeId(6), copy_btn),
            (NodeId(9), fork_btn),
            (NodeId(7), next_p),
            (NodeId(8), next_run),
        ],
        Some("Rune"),
    );

    let doc_el = ctx
        .get_or_create_platform_node(NodeId(1))
        .unwrap()
        .into_simple();
    // SAFETY: in-process COM provider call in unit test.
    let tp: ComPtr<ITextProvider> = unsafe {
        test_client::get_pattern_provider(&doc_el, UIA_TextPatternId)
            .unwrap()
            .unwrap()
            .cast()
            .unwrap()
    };

    // DocumentRange text stays clean (no injected U+FFFC between blocks).
    // SAFETY: in-process COM provider call in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(
        unsafe { test_client::range_get_text(&doc_r, -1) }
            .unwrap()
            .to_string_lossy(),
        "See Example Link here.\nNext line"
    );

    let rfc = |id: u64| -> ComPtr<ITextRangeProvider> {
        let el = ctx
            .get_or_create_platform_node(NodeId(id))
            .unwrap()
            .into_simple();
        let mut raw = ptr::null_mut();
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), el.as_raw(), &mut raw) }
            .ok()
            .unwrap();
        // SAFETY: `RangeFromChild` returns an owned `ITextRangeProvider`.
        unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
    };
    let enclosing = |r: &ComPtr<ITextRangeProvider>| -> String {
        let mut raw = ptr::null_mut();
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (r.vtbl().GetEnclosingElement)(r.as_raw(), &mut raw) }
            .ok()
            .unwrap();
        // SAFETY: `GetEnclosingElement` returns an owned `IRawElementProviderSimple`.
        let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(raw) }.unwrap();
        prop_bstr(&el, UIA_AutomationIdPropertyId)
    };
    let assert_no_children = |r: &ComPtr<ITextRangeProvider>| {
        let mut sa = ptr::null_mut();
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (r.vtbl().GetChildren)(r.as_raw(), &mut sa) }
            .ok()
            .unwrap();
        assert!(!sa.is_null());
        let (mut lb, mut ub) = (0i32, -1i32);
        // SAFETY: owned SAFEARRAY returned by `GetChildren`.
        unsafe {
            HResult(SafeArrayGetLBound(sa, 1, &mut lb)).ok().unwrap();
            HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok().unwrap();
            HResult(SafeArrayDestroy(sa)).ok().unwrap();
        }
        assert!(ub < lb, "embedded leaf must return empty children array");
    };

    let r_link = rfc(4);
    let r_copy = rfc(6);
    let r_fork = rfc(9);
    let r_b2 = rfc(2);
    let r_next = rfc(7);

    for (r, aid, next_expected) in [
        (&r_link, "link-1", "￼"),
        (&r_copy, "copy-1", "￼"),
        (&r_fork, "fork-1", "Next line"),
    ] {
        // Non-collapsed 1-cell U+FFFC range so NVDA UIAWebTextInfo does not report "blank".
        // SAFETY: in-process COM provider calls in unit test.
        unsafe {
            assert_eq!(
                test_client::range_compare_endpoints(
                    r,
                    TextPatternRangeEndpoint_Start,
                    r,
                    TextPatternRangeEndpoint_End,
                )
                .unwrap(),
                -1,
                "{aid} must not be collapsed"
            );
            assert_eq!(
                test_client::range_get_text(r, -1)
                    .unwrap()
                    .to_string_lossy(),
                "\u{FFFC}"
            );
            assert_eq!(
                test_client::range_get_text(r, 0).unwrap().to_string_lossy(),
                ""
            );
        }
        assert_eq!(enclosing(r), aid);
        assert_no_children(r);

        // Collapsing and expanding to Character/Line preserves the embedded element (for Enter/NVDA+Up).
        let mut cloned_raw = ptr::null_mut();
        // SAFETY: in-process COM provider calls in unit test.
        unsafe {
            (r.vtbl().Clone)(r.as_raw(), &mut cloned_raw).ok().unwrap();
            let cloned = ComPtr::<ITextRangeProvider>::from_raw(cloned_raw).unwrap();
            test_client::range_move_endpoint_by_range(
                &cloned,
                TextPatternRangeEndpoint_End,
                &cloned,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap();
            assert_eq!(
                test_client::range_compare_endpoints(
                    &cloned,
                    TextPatternRangeEndpoint_Start,
                    &cloned,
                    TextPatternRangeEndpoint_End,
                )
                .unwrap(),
                0
            );
            assert_eq!(
                test_client::range_get_text(&cloned, -1)
                    .unwrap()
                    .to_string_lossy(),
                ""
            );
            assert_eq!(enclosing(&cloned), aid);

            test_client::range_expand_to_enclosing_unit(&cloned, TextUnit_Character).unwrap();
            assert_eq!(
                test_client::range_get_text(&cloned, -1)
                    .unwrap()
                    .to_string_lossy(),
                "\u{FFFC}"
            );
            assert_eq!(enclosing(&cloned), aid);
            test_client::range_expand_to_enclosing_unit(&cloned, TextUnit_Line).unwrap();
            assert_eq!(enclosing(&cloned), aid);

            // Moving forward 1 line visits each consecutive embedded control, then exits to text.
            let mut moved = 0i32;
            (cloned.vtbl().Move)(cloned.as_raw(), TextUnit_Line, 1, &mut moved)
                .ok()
                .unwrap();
            assert_eq!(moved, 1);
            assert_eq!(
                test_client::range_get_text(&cloned, -1)
                    .unwrap()
                    .to_string_lossy(),
                next_expected
            );
        }
    }

    // Strict total order: b2.Start < link < copy < fork < next.Start.
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_b2,
                TextPatternRangeEndpoint_Start,
                &r_link,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap(),
            -1
        );
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_link,
                TextPatternRangeEndpoint_End,
                &r_copy,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap(),
            -1
        );
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_copy,
                TextPatternRangeEndpoint_End,
                &r_fork,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap(),
            -1
        );
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_fork,
                TextPatternRangeEndpoint_End,
                &r_next,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap(),
            -1
        );
    }

    // Removing the embedded child while the owning Document stays alive re-anchors the range
    // (matching Chromium AXPosition::AsValidPosition; NVDA makeTextInfo only catches RuntimeError).
    let mut handler = AdapterChangeHandler::new(&ctx);
    let mut tree = ctx.write_tree();
    let mut updated_doc = box_node(Role::Document, vec![NodeId(2), NodeId(7)]);
    updated_doc.set_author_id("doc");
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), updated_doc)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut handler,
    );
    drop(tree);
    let mut stale_enc = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(unsafe { (r_copy.vtbl().GetEnclosingElement)(r_copy.as_raw(), &mut stale_enc) }, HResult::S_OK);
    // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple`.
    let recovered = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(stale_enc) }.unwrap();
    assert_eq!(prop_bstr(&recovered, UIA_AutomationIdPropertyId), "doc");

    // Removing the Document itself still returns UIA_E_ELEMENTNOTAVAILABLE with a null out-pointer.
    let mut rm_handler = AdapterChangeHandler::new(&ctx);
    ctx.write_tree().apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(0), box_node(Role::Window, vec![]))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut rm_handler,
    );
    let mut dead_enc = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(unsafe { (r_copy.vtbl().GetEnclosingElement)(r_copy.as_raw(), &mut dead_enc) }, element_not_available());
    assert!(dead_enc.is_null());
}
