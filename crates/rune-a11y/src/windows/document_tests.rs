//! Unit tests for document-scoped Windows UIA `ITextProvider` / `ITextRangeProvider` methods
//! (`GetEnclosingElement`, `RangeFromChild`, `GetChildren`, `GetVisibleRanges`) and ancestor
//! `Role::Document` `UIA_Text_TextChangedEventId` bubbling.

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use core::mem::ManuallyDrop;
use core::ptr;
use core::sync::atomic::AtomicU32;
use std::sync::Arc;

use rune_core::com::{
    BStr, ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IUnknown, Variant,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::{
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VARIANT, VT_BSTR},
    },
    UI::Accessibility::*,
};

use crate::text::WeakPosition;
use crate::{
    A11yTree, ActionRequest, Node, NodeId, Rect, Role, TextSelection, TreeId,
    TreeInfo, TreeUpdate, UpdateKind,
};

use super::changes::AdapterChangeHandler;
use super::com::{
    IRawElementProviderSimple, IRawElementProviderSimpleVtbl, ITextProvider, ITextRangeProvider,
    test_client,
};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::node::PlatformNode;
use super::util::{QueuedEvent, invalid_arg};

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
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
    Context::new(WindowHandle(ptr::null_mut()), tree, Arc::new(DummyActionHandler), false)
}

fn apply_update(context: &Arc<Context>, update: TreeUpdate) -> Vec<QueuedEvent> {
    let mut handler = AdapterChangeHandler::new(context);
    let mut tree = context.write_tree();
    tree.apply_update(update, &mut handler);
    handler.finish(&tree);
    handler.queue
}

fn text_run(s: &str, bounds: Option<Rect>) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    if let Some(b) = bounds {
        n.set_bounds(b);
    }
    n
}

fn container(role: Role, key: &str, children: Vec<NodeId>, bounds: Option<Rect>) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(key);
    n.set_children(children);
    if let Some(b) = bounds {
        n.set_bounds(b);
    }
    n
}

fn simple_of(ctx: &Arc<Context>, id: NodeId) -> ComPtr<IRawElementProviderSimple> {
    ctx.get_or_create_platform_node(id).unwrap().into_simple()
}

fn text_provider_of(ctx: &Arc<Context>, id: NodeId) -> ComPtr<ITextProvider> {
    let simple = simple_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    let unk = unsafe { test_client::get_pattern_provider(&simple, UIA_TextPatternId) }
        .unwrap()
        .expect("expected TextPattern");
    unk.cast::<ITextProvider>().unwrap()
}

fn automation_id(el: &ComPtr<IRawElementProviderSimple>) -> String {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, UIA_AutomationIdPropertyId) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt()` was verified to be `VT_BSTR`; `ManuallyDrop` borrows without freeing.
    let bstr = ManuallyDrop::new(unsafe { BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal) });
    bstr.to_string_lossy()
}

fn range_text(range: &ComPtr<ITextRangeProvider>) -> String {
    // SAFETY: in-process COM range call in unit test.
    unsafe { test_client::range_get_text(range, -1) }.unwrap().to_string_lossy()
}

fn clone_range(range: &ComPtr<ITextRangeProvider>) -> ComPtr<ITextRangeProvider> {
    let mut out = ptr::null_mut();
    // SAFETY: in-process COM range call in unit test.
    unsafe { (range.vtbl().Clone)(range.as_raw(), &mut out) }.ok().unwrap();
    // SAFETY: `Clone` returned a newly owned `ITextRangeProvider`.
    unsafe { ComPtr::from_raw(out) }.unwrap()
}

fn range_from_child_raw(
    tp: &ComPtr<ITextProvider>,
    child: *mut c_void,
) -> ComResult<ComPtr<ITextRangeProvider>> {
    let mut out = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), child, &mut out) }.ok()?;
    // SAFETY: `RangeFromChild` returned an owned `ITextRangeProvider` on success.
    unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_FAIL)
}

fn enclosing_id(range: &ComPtr<ITextRangeProvider>) -> String {
    let mut out = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (range.vtbl().GetEnclosingElement)(range.as_raw(), &mut out) }.ok().unwrap();
    // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple`.
    let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(out) }.unwrap();
    automation_id(&el)
}

fn unpack_unknowns(sa: *mut SAFEARRAY) -> Vec<ComPtr<IUnknown>> {
    assert!(!sa.is_null(), "SAFEARRAY must not be null");
    let mut items = Vec::new();
    // SAFETY: `sa` is a 1D `VT_UNKNOWN` SAFEARRAY owned by this test helper.
    let res = unsafe {
        let (mut lb, mut ub) = (0i32, -1i32);
        let read = HResult(SafeArrayGetLBound(sa, 1, &mut lb))
            .ok()
            .and_then(|()| HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok())
            .and_then(|()| {
                for i in lb..=ub {
                    let mut raw: *mut c_void = ptr::null_mut();
                    HResult(SafeArrayGetElement(sa, &i, ptr::from_mut(&mut raw).cast())).ok()?;
                    items.push(ComPtr::<IUnknown>::from_raw(raw).expect("non-null element"));
                }
                Ok(())
            });
        let destroy = HResult(SafeArrayDestroy(sa)).ok();
        read.and(destroy)
    };
    res.expect("unpack SAFEARRAY");
    items
}

fn child_ids(range: &ComPtr<ITextRangeProvider>) -> Vec<String> {
    let mut sa = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (range.vtbl().GetChildren)(range.as_raw(), &mut sa) }.ok().unwrap();
    unpack_unknowns(sa)
        .into_iter()
        .map(|u| automation_id(&u.cast::<IRawElementProviderSimple>().unwrap()))
        .collect()
}

fn visible_texts(tp: &ComPtr<ITextProvider>) -> Vec<String> {
    let mut sa = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp.vtbl().GetVisibleRanges)(tp.as_raw(), &mut sa) }.ok().unwrap();
    unpack_unknowns(sa)
        .into_iter()
        .map(|u| range_text(&u.cast::<ITextRangeProvider>().unwrap()))
        .collect()
}

#[repr(C)]
struct ForeignSimpleCom {
    vtbl: *const IRawElementProviderSimpleVtbl,
    refs: AtomicU32,
}

// SAFETY: `ForeignSimpleCom` is `#[repr(C)]` with its single vtable pointer at slot 0 and refcount 1.
unsafe impl ComServer for ForeignSimpleCom {
    fn ref_count(&self) -> &AtomicU32 { &self.refs }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IRawElementProviderSimple::IID).then_some(this.cast())
    }
}

unsafe extern "system" fn fs_opts(_: *mut c_void, _: *mut ProviderOptions) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn fs_pat(_: *mut c_void, _: UIA_PATTERN_ID, _: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn fs_prop(_: *mut c_void, _: UIA_PROPERTY_ID, _: *mut VARIANT) -> HResult { HResult::E_NOTIMPL }
unsafe extern "system" fn fs_host(_: *mut c_void, _: *mut *mut c_void) -> HResult { HResult::E_NOTIMPL }

static FOREIGN_SIMPLE_VTBL: IRawElementProviderSimpleVtbl = IRawElementProviderSimpleVtbl {
    base: iunknown_vtbl_for_slot::<ForeignSimpleCom, 0>(),
    ProviderOptions: fs_opts,
    GetPatternProvider: fs_pat,
    GetPropertyValue: fs_prop,
    HostRawElementProvider: fs_host,
};

fn make_foreign_simple() -> ComPtr<IRawElementProviderSimple> {
    let raw = Box::into_raw(Box::new(ForeignSimpleCom {
        vtbl: &FOREIGN_SIMPLE_VTBL,
        refs: AtomicU32::new(1),
    }))
    .cast::<c_void>();
    // SAFETY: `raw` is a fresh `ForeignSimpleCom` with refcount 1.
    unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
}

/// Builds a rich document:
/// Window(0) -> [Document(1,"doc"), Button(20,"outside")]
/// Document(1) -> [
///   GenericContainer(2) -> [Heading(3,"h") -> TextRun(4,"Hi")],
///   Paragraph(5,"p1") -> [TextRun(6,"Hello "), Link(7,"link") -> TextRun(8,"world")],
///   Image(9,"img"),
///   List(10,"list") -> [ListItem(11,"li") -> TextRun(12,"item")],
///   TextInput(13,"nested-in") -> [Label(14,"nested-in-lbl") -> TextRun(15,"edit")],
///   Document(16,"nested-doc") -> [Paragraph(17,"nested-doc-p") -> TextRun(18,"sub")],
/// ]
fn rich_doc_context() -> Arc<Context> {
    let r = |y: f64| Some(Rect::new(0.0, y, 100.0, y + 10.0));
    let mut h = container(Role::Heading, "h", vec![NodeId(4)], r(0.0));
    h.set_level(2);
    make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1), NodeId(20)], None)),
        (
            NodeId(1),
            container(
                Role::Document,
                "doc",
                vec![NodeId(2), NodeId(5), NodeId(9), NodeId(10), NodeId(13), NodeId(16)],
                Some(Rect::new(0.0, 0.0, 100.0, 100.0)),
            ),
        ),
        (NodeId(2), container(Role::GenericContainer, "gen", vec![NodeId(3)], None)),
        (NodeId(3), h),
        (NodeId(4), text_run("Hi", r(0.0))),
        (NodeId(5), container(Role::Paragraph, "p1", vec![NodeId(6), NodeId(7)], r(10.0))),
        (NodeId(6), text_run("Hello ", r(10.0))),
        (NodeId(7), container(Role::Link, "link", vec![NodeId(8)], r(10.0))),
        (NodeId(8), text_run("world", r(10.0))),
        (NodeId(9), container(Role::Image, "img", vec![], r(20.0))),
        (NodeId(10), container(Role::List, "list", vec![NodeId(11)], r(30.0))),
        (NodeId(11), container(Role::ListItem, "li", vec![NodeId(12)], r(30.0))),
        (NodeId(12), text_run("item", r(30.0))),
        (NodeId(13), container(Role::TextInput, "nested-in", vec![NodeId(14)], r(40.0))),
        (NodeId(14), container(Role::Label, "nested-in-lbl", vec![NodeId(15)], r(40.0))),
        (NodeId(15), text_run("edit", r(40.0))),
        (NodeId(16), container(Role::Document, "nested-doc", vec![NodeId(17)], r(50.0))),
        (NodeId(17), container(Role::Paragraph, "nested-doc-p", vec![NodeId(18)], r(50.0))),
        (NodeId(18), text_run("sub", r(50.0))),
        (NodeId(20), container(Role::Button, "outside", vec![], None)),
    ])
}

#[test]
fn enclosing_element_and_children_respect_hierarchy_and_boundaries() {
    let ctx = rich_doc_context();
    let tp = text_provider_of(&ctx, NodeId(1));
    // SAFETY: in-process COM call in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    assert_eq!(range_text(&doc_r), "Hi\nHello world\nitem");
    assert_eq!(enclosing_id(&doc_r), "doc");
    // Direct included children only: `GenericContainer` skipped; nested input/doc internals excluded.
    assert_eq!(child_ids(&doc_r), vec!["h", "p1", "img", "list", "nested-in", "nested-doc"]);

    let r_h = range_from_child_raw(&tp, simple_of(&ctx, NodeId(3)).as_raw()).unwrap();
    let r_p1 = range_from_child_raw(&tp, simple_of(&ctx, NodeId(5)).as_raw()).unwrap();
    let r_link = range_from_child_raw(&tp, simple_of(&ctx, NodeId(7)).as_raw()).unwrap();
    assert_eq!(range_text(&r_h), "Hi");
    assert_eq!(range_text(&r_p1), "Hello world");
    assert_eq!(range_text(&r_link), "world");
    assert_eq!(enclosing_id(&r_h), "h");
    assert_eq!(enclosing_id(&r_p1), "p1");
    assert_eq!(enclosing_id(&r_link), "link");
    assert_eq!(child_ids(&r_p1), vec!["link"]);
    assert!(child_ids(&r_link).is_empty());

    // Prefix before link stays inside `p1` and does not include `link`.
    let r_pre = clone_range(&r_p1);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &r_pre,
            TextPatternRangeEndpoint_End,
            &r_link,
            TextPatternRangeEndpoint_Start,
        )
    }
    .unwrap();
    assert_eq!(range_text(&r_pre), "Hello ");
    assert_eq!(enclosing_id(&r_pre), "p1");
    assert!(child_ids(&r_pre).is_empty());

    // Spanning `h` through `p1` yields LCA `doc` and only `["h", "p1"]`.
    let r_hp = clone_range(&r_h);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &r_hp,
            TextPatternRangeEndpoint_End,
            &r_p1,
            TextPatternRangeEndpoint_End,
        )
    }
    .unwrap();
    assert_eq!(enclosing_id(&r_hp), "doc");
    assert_eq!(child_ids(&r_hp), vec!["h", "p1"]);

    // Degenerate caret range stays inside `link` and returns empty non-null `SAFEARRAY`.
    let r_deg = clone_range(&r_link);
    // SAFETY: in-process COM call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &r_deg,
            TextPatternRangeEndpoint_End,
            &r_link,
            TextPatternRangeEndpoint_Start,
        )
    }
    .unwrap();
    assert_eq!(range_text(&r_deg), "");
    assert_eq!(enclosing_id(&r_deg), "link");
    assert!(child_ids(&r_deg).is_empty());
}

#[test]
fn range_from_child_handles_textless_and_rejects_invalid_targets() {
    let ctx = rich_doc_context();
    let other_ctx = rich_doc_context();
    let tp = text_provider_of(&ctx, NodeId(1));

    // Textless embedded image -> non-collapsed 1-cell `U+FFFC` range strictly before `list` text.
    let r_img = range_from_child_raw(&tp, simple_of(&ctx, NodeId(9)).as_raw()).unwrap();
    let r_list = range_from_child_raw(&tp, simple_of(&ctx, NodeId(10)).as_raw()).unwrap();
    assert_eq!(range_text(&r_img), "");
    assert_eq!(enclosing_id(&r_img), "img");
    assert!(child_ids(&r_img).is_empty());
    // SAFETY: in-process COM calls in unit test.
    assert_eq!(
        unsafe {
            test_client::range_compare_endpoints(
                &r_img,
                TextPatternRangeEndpoint_Start,
                &r_img,
                TextPatternRangeEndpoint_End,
            )
        }
        .unwrap(),
        -1
    );
    // SAFETY: in-process COM call in unit test.
    assert_eq!(
        unsafe {
            test_client::range_compare_endpoints(
                &r_img,
                TextPatternRangeEndpoint_End,
                &r_list,
                TextPatternRangeEndpoint_Start,
            )
        }
        .unwrap(),
        -1
    );

    // Embedded `TextInput` boundary -> non-collapsed 1-cell `U+FFFC` range (does not include `"edit"`).
    let r_in = range_from_child_raw(&tp, simple_of(&ctx, NodeId(13)).as_raw()).unwrap();
    assert_eq!(range_text(&r_in), "");
    // Value-bearing embedded `TextInput` exposes its parent as enclosing and itself in `GetChildren`
    // so NVDA sets `isEmbedded = True` and announces its value.
    assert_eq!(enclosing_id(&r_in), "doc");
    assert_eq!(child_ids(&r_in), vec!["nested-in"]);
    // SAFETY: in-process COM call in unit test.
    assert_eq!(
        unsafe {
            test_client::range_compare_endpoints(
                &r_in,
                TextPatternRangeEndpoint_Start,
                &r_in,
                TextPatternRangeEndpoint_End,
            )
        }
        .unwrap(),
        -1
    );

    // Invalid pointers and out-of-scope nodes -> E_INVALIDARG.
    let foreign = make_foreign_simple();
    assert_eq!(range_from_child_raw(&tp, ptr::null_mut()).map(|_| ()), Err(invalid_arg()));
    assert_eq!(range_from_child_raw(&tp, foreign.as_raw()).map(|_| ()), Err(invalid_arg()));
    assert_eq!(
        range_from_child_raw(&tp, simple_of(&other_ctx, NodeId(3)).as_raw()).map(|_| ()),
        Err(invalid_arg())
    );
    // Document self returns its full DocumentRange (matching Chromium / NVDA quick-nav).
    let r_self = range_from_child_raw(&tp, simple_of(&ctx, NodeId(1)).as_raw()).unwrap();
    // SAFETY: in-process COM calls in unit test.
    unsafe {
        let doc = test_client::document_range(&tp).unwrap();
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_self,
                TextPatternRangeEndpoint_Start,
                &doc,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap(),
            0
        );
        assert_eq!(
            test_client::range_compare_endpoints(
                &r_self,
                TextPatternRangeEndpoint_End,
                &doc,
                TextPatternRangeEndpoint_End,
            )
            .unwrap(),
            0
        );
    }
    // Ancestor, sibling outside doc, and descendants inside nested input/document.
    for bad in [NodeId(0), NodeId(20), NodeId(14), NodeId(15), NodeId(17), NodeId(18)] {
        assert_eq!(
            range_from_child_raw(&tp, simple_of(&ctx, bad).as_raw()).map(|_| ()),
            Err(invalid_arg()),
            "expected E_INVALIDARG for {bad:?}"
        );
    }

    // Dead (removed) node pointer -> E_INVALIDARG.
    let removed_el = simple_of(&ctx, NodeId(9));
    apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(
                NodeId(1),
                container(
                    Role::Document,
                    "doc",
                    vec![NodeId(2), NodeId(5), NodeId(10), NodeId(13), NodeId(16)],
                    Some(Rect::new(0.0, 0.0, 100.0, 100.0)),
                ),
            )],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(range_from_child_raw(&tp, removed_el.as_raw()).map(|_| ()), Err(invalid_arg()));
}

#[test]
fn visible_ranges_clip_offscreen_runs_and_return_non_null_empty_array() {
    // ScrollView clips to y in [0, 50]; run0 [0,20] visible, run1 [80,100] offscreen,
    // run2 [30,60] partially visible -> two separate visible ranges ["A", "C"].
    let mut scroll = container(Role::ScrollView, "sv", vec![NodeId(2)], Some(Rect::new(0.0, 0.0, 100.0, 50.0)));
    scroll.set_clips_children();
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), scroll),
        (
            NodeId(2),
            container(
                Role::Document,
                "doc",
                vec![NodeId(3), NodeId(4), NodeId(5)],
                Some(Rect::new(0.0, 0.0, 100.0, 200.0)),
            ),
        ),
        (NodeId(3), text_run("A", Some(Rect::new(0.0, 0.0, 50.0, 20.0)))),
        (NodeId(4), text_run("B", Some(Rect::new(0.0, 80.0, 50.0, 100.0)))),
        (NodeId(5), text_run("C", Some(Rect::new(0.0, 30.0, 50.0, 60.0)))),
    ]);
    let tp = text_provider_of(&ctx, NodeId(2));
    assert_eq!(visible_texts(&tp), vec!["A", "C"]);

    // Contiguous visible runs merge into one range.
    let mut scroll_all = container(Role::ScrollView, "sv", vec![NodeId(2)], Some(Rect::new(0.0, 0.0, 100.0, 200.0)));
    scroll_all.set_clips_children();
    apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), scroll_all)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(visible_texts(&tp), vec!["ABC"]);

    // Completely offscreen viewport -> empty non-null SAFEARRAY.
    let mut scroll_none = container(Role::ScrollView, "sv", vec![NodeId(2)], Some(Rect::new(0.0, 300.0, 100.0, 350.0)));
    scroll_none.set_clips_children();
    apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), scroll_none)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(visible_texts(&tp).is_empty());

    // Empty document (zero text runs) -> empty non-null SAFEARRAY.
    let empty_ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), container(Role::Document, "empty", vec![], None)),
    ]);
    let pnode = PlatformNode { context: Arc::downgrade(&empty_ctx), node_id: Some(NodeId(1)) };
    let sa = pnode.text_get_visible_ranges().unwrap();
    assert!(unpack_unknowns(sa).is_empty());
}

fn text_changed_ids(events: &[QueuedEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            QueuedEvent::Simple { element, event_id } if *event_id == UIA_Text_TextChangedEventId => {
                Some(automation_id(element))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn text_changed_bubbles_to_nearest_document_deduped_without_crossing_boundaries() {
    let mut long_in = container(Role::MultilineTextInput, "long-in", vec![], None);
    long_in.set_value("hello");
    long_in.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(10), character_index: 0 },
        focus: WeakPosition { node: NodeId(10), character_index: 5 },
    });
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (
            NodeId(1),
            container(
                Role::Document,
                "outer-doc",
                vec![NodeId(2), NodeId(4), NodeId(6), NodeId(10)],
                None,
            ),
        ),
        (NodeId(2), container(Role::Label, "lbl1", vec![NodeId(3)], None)),
        (NodeId(3), text_run("one", None)),
        (NodeId(4), container(Role::Label, "lbl2", vec![NodeId(5)], None)),
        (NodeId(5), text_run("two", None)),
        (NodeId(6), container(Role::Document, "inner-doc", vec![NodeId(7)], None)),
        (NodeId(7), container(Role::Label, "inner-lbl", vec![NodeId(8)], None)),
        (NodeId(8), text_run("sub", None)),
        (NodeId(10), long_in),
    ]);

    // Updating two sibling labels bubbles to `outer-doc` exactly once.
    let ev1 = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(3), text_run("ONE", None)), (NodeId(5), text_run("TWO", None))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let ids1 = text_changed_ids(&ev1);
    assert!(ids1.iter().any(|s| s == "lbl1"));
    assert!(ids1.iter().any(|s| s == "lbl2"));
    assert_eq!(ids1.iter().filter(|s| s.as_str() == "outer-doc").count(), 1);
    assert!(!ids1.iter().any(|s| s == "inner-doc"));

    // Updating nested `inner-doc` label bubbles to `inner-doc`, NOT `outer-doc`.
    let ev2 = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(8), text_run("SUB", None))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let ids2 = text_changed_ids(&ev2);
    assert!(ids2.iter().any(|s| s == "inner-lbl"));
    assert_eq!(ids2.iter().filter(|s| s.as_str() == "inner-doc").count(), 1);
    assert!(!ids2.iter().any(|s| s == "outer-doc"));

    // Updating nested `long_text` `MultilineTextInput` notifies itself, NOT `outer-doc`.
    let mut long_in2 = container(Role::MultilineTextInput, "long-in", vec![], None);
    long_in2.set_value("hello world");
    long_in2.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(10), character_index: 0 },
        focus: WeakPosition { node: NodeId(10), character_index: 11 },
    });
    let ev3 = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(10), long_in2)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let ids3 = text_changed_ids(&ev3);
    assert!(ids3.iter().any(|s| s == "long-in"));
    assert!(!ids3.iter().any(|s| s == "outer-doc"));
}

#[test]
fn get_children_includes_partially_overlapping_children_and_excludes_enclosing() {
    let r = |y: f64| Some(Rect::new(0.0, y, 100.0, y + 10.0));
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)], None)),
        (NodeId(2), container(Role::Paragraph, "p1", vec![NodeId(3)], r(0.0))),
        (NodeId(3), text_run("Hello", r(0.0))),
        (NodeId(4), container(Role::Paragraph, "p2", vec![NodeId(5)], r(10.0))),
        (NodeId(5), text_run("Mid", r(10.0))),
        (NodeId(6), container(Role::Paragraph, "p3", vec![NodeId(7)], r(20.0))),
        (NodeId(7), text_run("World", r(20.0))),
    ]);
    let tp = text_provider_of(&ctx, NodeId(1));
    let move_ep = |range: &ComPtr<ITextRangeProvider>, ep: TextPatternRangeEndpoint, count: i32| {
        let mut moved = 0i32;
        // SAFETY: in-process COM range call in unit test.
        unsafe {
            (range.vtbl().MoveEndpointByUnit)(range.as_raw(), ep, TextUnit_Character, count, &mut moved)
        }
        .ok()
        .unwrap();
        moved
    };

    // Start 2 chars into "Hello" ("llo"), end 2 chars before end of "World" ("Wor").
    // Per Win32 `ITextRangeProvider::GetChildren`, partially overlapping boundary paragraphs
    // are included alongside the fully enclosed middle paragraph.
    // SAFETY: in-process COM call in unit test.
    let mid = unsafe { test_client::document_range(&tp) }.unwrap();
    assert_eq!(move_ep(&mid, TextPatternRangeEndpoint_Start, 2), 2);
    assert_eq!(move_ep(&mid, TextPatternRangeEndpoint_End, -2), -2);
    assert_eq!(range_text(&mid), "llo\nMid\nWor");
    assert_eq!(enclosing_id(&mid), "doc");
    assert_eq!(child_ids(&mid), vec!["p1", "p2", "p3"]);

    // Non-overlapping trailing paragraph `p3` is excluded when ending midway through `p2`.
    let partial_12 = clone_range(&mid);
    assert_eq!(move_ep(&partial_12, TextPatternRangeEndpoint_End, -4), -4);
    assert_eq!(range_text(&partial_12), "llo\nMi");
    assert_eq!(enclosing_id(&partial_12), "doc");
    assert_eq!(child_ids(&partial_12), vec!["p1", "p2"]);

    // Subrange strictly inside `p1` ("ell") has `enclosing == p1` and must not return `p1` itself.
    let r_p1 = range_from_child_raw(&tp, simple_of(&ctx, NodeId(2)).as_raw()).unwrap();
    assert!(child_ids(&r_p1).is_empty());
    let inner = clone_range(&r_p1);
    assert_eq!(move_ep(&inner, TextPatternRangeEndpoint_Start, 1), 1);
    assert_eq!(move_ep(&inner, TextPatternRangeEndpoint_End, -1), -1);
    assert_eq!(range_text(&inner), "ell");
    assert_eq!(enclosing_id(&inner), "p1");
    assert!(child_ids(&inner).is_empty());
}

#[test]
fn visible_ranges_skip_omitted_run_bounds_and_clip_long_text_drawn_lines() {
    // A `TextRun` with omitted bounds (`None`) inside a visible paragraph must not be reported.
    let vis = Some(Rect::new(0.0, 0.0, 100.0, 40.0));
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4)], vis)),
        (NodeId(2), container(Role::Paragraph, "p-clipped", vec![NodeId(3)], vis)),
        (NodeId(3), text_run("omitted", None)),
        (NodeId(4), container(Role::Paragraph, "p-vis", vec![NodeId(5)], vis)),
        (NodeId(5), text_run("shown", vis)),
    ]);
    let tp = text_provider_of(&ctx, NodeId(1));
    assert_eq!(visible_texts(&tp), vec!["shown"]);

    // `long_text` field with drawn lines: empty, partially offscreen, no lines, and fully offscreen.
    let make_long = |value: &str, segs: &[(&str, Option<Rect>)]| {
        let mut field = container(Role::MultilineTextInput, "lf", vec![], vis);
        field.set_value(value);
        field.set_text_selection(TextSelection {
            anchor: WeakPosition { node: NodeId(1), character_index: 0 },
            focus: WeakPosition { node: NodeId(1), character_index: 0 },
        });
        let mut nodes = vec![(NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None))];
        if !segs.is_empty() {
            field.set_children(vec![NodeId(2)]);
            let seg_ids: Vec<NodeId> = (0..segs.len()).map(|i| NodeId(10 + i as u64)).collect();
            let mut lbox = container(Role::GenericContainer, "0:0", seg_ids.clone(), vis);
            lbox.set_class_name("\x1frune-lines");
            nodes.push((NodeId(1), field));
            nodes.push((NodeId(2), lbox));
            for (id, (span, bounds)) in seg_ids.into_iter().zip(segs.iter().copied()) {
                let mut seg = container(Role::GenericContainer, span, vec![], bounds);
                seg.set_class_name("\x1frune-line");
                nodes.push((id, seg));
            }
        } else {
            nodes.push((NodeId(1), field));
        }
        let c = make_context(nodes);
        visible_texts(&text_provider_of(&c, NodeId(1)))
    };

    // Empty value returns empty non-null SAFEARRAY.
    assert!(make_long("", &[("0:0", Some(Rect::new(0.0, 0.0, 50.0, 10.0)))]).is_empty());
    // Non-empty without drawn lines returns empty (does not fabricate 0..len).
    assert!(make_long("alpha\nbeta\ngamma", &[]).is_empty());
    // Partially offscreen: first two contiguous lines merge; third (offscreen) and fourth (None) skipped.
    assert_eq!(
        make_long(
            "alpha\nbeta\ngamma\ndelta",
            &[
                ("0:6", Some(Rect::new(0.0, 0.0, 50.0, 15.0))),
                ("6:11", Some(Rect::new(0.0, 15.0, 50.0, 30.0))),
                ("11:17", Some(Rect::new(0.0, 80.0, 50.0, 95.0))),
                ("17:22", None),
            ],
        ),
        vec!["alpha\nbeta\n"]
    );
    // Fully offscreen drawn lines return empty non-null SAFEARRAY.
    assert!(
        make_long(
            "alpha\nbeta",
            &[
                ("0:6", Some(Rect::new(0.0, 100.0, 50.0, 115.0))),
                ("6:10", Some(Rect::new(0.0, 115.0, 50.0, 130.0))),
            ],
        )
        .is_empty()
    );
}

#[test]
fn text_changed_bubbles_through_hidden_intermediate_paragraph_and_stops_at_input() {
    let mut hidden_p = container(Role::Paragraph, "hidden-p", vec![NodeId(3), NodeId(4)], None);
    hidden_p.set_hidden();
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(5)], None)),
        (NodeId(2), hidden_p),
        (NodeId(3), text_run("a", None)),
        (NodeId(4), text_run("b", None)),
        (NodeId(5), container(Role::TextInput, "in", vec![NodeId(6)], None)),
        (NodeId(6), text_run("x", None)),
    ]);

    // Two runs changed inside a hidden intermediate paragraph still bubble once to `doc`.
    let ev = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(3), text_run("A", None)), (NodeId(4), text_run("B", None))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let ids = text_changed_ids(&ev);
    assert_eq!(ids.iter().filter(|s| s.as_str() == "doc").count(), 1);
    assert!(!ids.iter().any(|s| s == "hidden-p"));

    // Updating a `TextRun` inside a nested `TextInput` notifies `in`, NOT `doc`.
    let ev_in = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(6), text_run("X", None))],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let ids_in = text_changed_ids(&ev_in);
    assert!(ids_in.iter().any(|s| s == "in"));
    assert!(!ids_in.iter().any(|s| s == "doc"));
}

#[test]
fn empty_document_exposes_text_pattern_and_single_selection() {
    use super::com::ITextProvider2;

    let supported_sel = |tp: &ComPtr<ITextProvider>| -> SupportedTextSelection {
        let mut out = SupportedTextSelection_None;
        // SAFETY: in-process COM call in unit test.
        unsafe { (tp.vtbl().SupportedTextSelection)(tp.as_raw(), &mut out) }.ok().unwrap();
        out
    };

    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1), NodeId(3), NodeId(4)], None)),
        (NodeId(1), container(Role::Document, "empty", vec![NodeId(2)], None)),
        (NodeId(2), container(Role::Button, "btn", vec![], None)),
        (NodeId(3), container(Role::TextInput, "empty-in", vec![], None)),
        (NodeId(4), container(Role::Label, "sib", vec![NodeId(5)], None)),
        (NodeId(5), text_run("out", None)),
    ]);

    let doc_simple = simple_of(&ctx, NodeId(1));
    // SAFETY: in-process COM provider call in unit test.
    assert!(unsafe { test_client::get_pattern_provider(&doc_simple, UIA_TextPattern2Id) }.unwrap().is_some());
    // SAFETY: in-process COM provider call in unit test.
    assert!(unsafe { test_client::get_pattern_provider(&simple_of(&ctx, NodeId(3)), UIA_TextPatternId) }.unwrap().is_none());

    let tp = text_provider_of(&ctx, NodeId(1));
    assert_eq!(supported_sel(&tp), SupportedTextSelection_Single);
    assert_eq!(supported_sel(&text_provider_of(&ctx, NodeId(4))), SupportedTextSelection_None);

    // SAFETY: in-process COM provider call in unit test.
    let r = unsafe { test_client::document_range(&tp) }.unwrap();
    assert_eq!(range_text(&r), "");
    assert_eq!(enclosing_id(&r), "empty");
    assert_eq!(child_ids(&r), vec!["btn"]);
    assert!(visible_texts(&tp).is_empty());
    let cloned = clone_range(&r);
    // SAFETY: in-process COM provider call in unit test.
    assert!(unsafe { test_client::range_compare(&r, &cloned) }.unwrap());
    let mut moved = -1;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Move)(r.as_raw(), TextUnit_Character, 1, &mut moved) }.ok().unwrap();
    assert_eq!(moved, 0);
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(&r, TextUnit_Character) }.unwrap();
    let r_btn = range_from_child_raw(&tp, simple_of(&ctx, NodeId(2)).as_raw()).unwrap();
    assert_eq!(range_text(&r_btn), "");
    assert_eq!(enclosing_id(&r_btn), "btn");

    let mut sel_sa = ptr::null_mut();
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp.vtbl().GetSelection)(tp.as_raw(), &mut sel_sa) }.ok().unwrap();
    assert!(sel_sa.is_null());
    let tp2: ComPtr<ITextProvider2> = doc_simple.cast().unwrap();
    let (mut active, mut caret_raw) = (0, ptr::null_mut());
    // SAFETY: in-process COM call in unit test.
    unsafe { (tp2.vtbl().GetCaretRange)(tp2.as_raw(), &mut active, &mut caret_raw) }.ok().unwrap();
    // SAFETY: `GetCaretRange` returned an owned `ITextRangeProvider`.
    let caret = unsafe { ComPtr::<ITextRangeProvider>::from_raw(caret_raw) }.unwrap();
    assert_eq!(range_text(&caret), "");

    apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![
                (NodeId(1), container(Role::Document, "empty", vec![NodeId(2), NodeId(6)], None)),
                (NodeId(6), text_run("hi", None)),
            ],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    // Owning Document is still alive: stale empty_runs ranges recover cleanly instead of returning
    // UIA_E_ELEMENTNOTAVAILABLE (NVDA UIAWebTreeInterceptor.makeTextInfo only catches RuntimeError).
    // `r` expanded onto `btn` above while `cloned` stayed on the full document span.
    assert_eq!(range_text(&cloned), "hi");
    assert_eq!(range_text(&r), "");
    assert_eq!(enclosing_id(&r), "btn");
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(&r, TextUnit_Document) }.unwrap();
    assert_eq!(range_text(&r), "hi");
    assert_eq!(supported_sel(&tp), SupportedTextSelection_Single);
}

#[test]
fn truly_empty_document_has_no_children_and_encloses_self() {
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)], None)),
        (NodeId(1), container(Role::Document, "empty", vec![], None)),
    ]);
    let tp = text_provider_of(&ctx, NodeId(1));
    // SAFETY: in-process COM call in unit test.
    let r = unsafe { test_client::document_range(&tp) }.unwrap();
    assert_eq!(range_text(&r), "");
    assert_eq!(enclosing_id(&r), "empty");
    assert!(child_ids(&r).is_empty());
}
