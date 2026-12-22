//! Unit tests for Windows UIA `Role::RootWebArea` nested controls and boundaries, empty/control-only
//! `RootWebArea` text ranges, scroll-pane focus redirection and event suppression, and live-document
//! stale `ITextRangeProvider` re-anchoring.

#![allow(non_upper_case_globals)]

use core::mem::ManuallyDrop;
use core::ptr;
use std::sync::{Arc, Mutex};

use rune_core::com::{BStr, ComPtr, HResult, Variant};
use rune_win32::Win32::{
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VT_BOOL, VT_BSTR, VT_I4},
    },
    UI::Accessibility::{
        SupportedTextSelection, SupportedTextSelection_Single, TextPatternRangeEndpoint,
        TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character,
        TextUnit_Document, TextUnit_Line, TextUnit_Word, UIA_AutomationFocusChangedEventId,
        UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
        UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_IsKeyboardFocusablePropertyId,
        UIA_PaneControlTypeId, UIA_TextChildPatternId, UIA_TextPattern2Id, UIA_TextPatternId,
        UIA_ValuePatternId,
    },
};

use crate::{
    A11yTree, Action, ActionRequest, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate,
    UpdateKind,
};

use super::changes::AdapterChangeHandler;
use super::com::{
    IRawElementProviderFragment, IRawElementProviderSimple, ITextChildProvider, ITextProvider,
    ITextProvider2, ITextRangeProvider, test_client,
};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::util::{QueuedEvent, element_not_available, framework_id_for};

struct RecordingHandler(Arc<Mutex<Vec<ActionRequest>>>);

impl ActionHandlerNoMut for RecordingHandler {
    fn do_action(&self, request: ActionRequest) {
        self.0.lock().unwrap().push(request);
    }
}

fn make_ctx(
    nodes: Vec<(NodeId, Node)>,
    focus: NodeId,
    host_focused: bool,
) -> (Arc<Context>, Arc<Mutex<Vec<ActionRequest>>>) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let mut info = TreeInfo::new(NodeId(0));
    info.toolkit_name = Some("Rune");
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(info),
            tree_id: TreeId::ROOT,
            focus,
            kind: UpdateKind::Full,
        },
        host_focused,
    );
    let ctx = Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(RecordingHandler(Arc::clone(&actions))),
        false,
    );
    (ctx, actions)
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

fn focusable_box(role: Role, aid: &str, children: Vec<NodeId>) -> Node {
    let mut n = box_n(role, aid, children);
    n.add_action(Action::Focus);
    n
}

fn run_n(s: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n
}

fn simple_of(ctx: &Arc<Context>, id: u64) -> ComPtr<IRawElementProviderSimple> {
    ctx.get_or_create_platform_node(NodeId(id))
        .unwrap()
        .into_simple()
}

fn prop_bstr(el: &ComPtr<IRawElementProviderSimple>, id: i32) -> String {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt() == VT_BSTR`; `ManuallyDrop` borrows `bstrVal` owned by `val`.
    unsafe {
        ManuallyDrop::new(BStr::from_raw(
            val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal,
        ))
    }
    .to_string_lossy()
}

fn prop_i32(el: &ComPtr<IRawElementProviderSimple>, id: i32) -> i32 {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
    assert_eq!(val.vt(), VT_I4);
    // SAFETY: `vt() == VT_I4`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.lVal }
}

fn prop_bool(el: &ComPtr<IRawElementProviderSimple>, id: i32) -> bool {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, id) }.unwrap();
    assert_eq!(val.vt(), VT_BOOL);
    // SAFETY: `vt() == VT_BOOL`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0 }
}

fn has_pattern(el: &ComPtr<IRawElementProviderSimple>, id: i32) -> bool {
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::get_pattern_provider(el, id) }
        .unwrap()
        .is_some()
}

fn tp_of(ctx: &Arc<Context>, id: u64) -> ComPtr<ITextProvider> {
    let el = simple_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::get_pattern_provider(&el, UIA_TextPatternId) }
        .unwrap()
        .expect("expected TextPattern")
        .cast::<ITextProvider>()
        .unwrap()
}

fn tc_of(ctx: &Arc<Context>, id: u64) -> ComPtr<ITextChildProvider> {
    let el = simple_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::get_pattern_provider(&el, UIA_TextChildPatternId) }
        .unwrap()
        .expect("expected TextChildPattern")
        .cast::<ITextChildProvider>()
        .unwrap()
}

fn rfc(ctx: &Arc<Context>, tp: &ComPtr<ITextProvider>, id: u64) -> ComPtr<ITextRangeProvider> {
    let el = simple_of(ctx, id);
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), el.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: `RangeFromChild` returned an owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
}

fn text_of(r: &ComPtr<ITextRangeProvider>) -> String {
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::range_get_text(r, -1) }
        .unwrap()
        .to_string_lossy()
}

fn clone_r(r: &ComPtr<ITextRangeProvider>) -> ComPtr<ITextRangeProvider> {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (r.vtbl().Clone)(r.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: `Clone` returned an owned `ITextRangeProvider`.
    unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
}

fn enclosing_aid(r: &ComPtr<ITextRangeProvider>) -> String {
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (r.vtbl().GetEnclosingElement)(r.as_raw(), &mut raw) }
        .ok()
        .unwrap();
    // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple`.
    let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(raw) }.unwrap();
    prop_bstr(&el, UIA_AutomationIdPropertyId)
}

fn child_aids(r: &ComPtr<ITextRangeProvider>) -> Vec<String> {
    let mut sa: *mut SAFEARRAY = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (r.vtbl().GetChildren)(r.as_raw(), &mut sa) }
        .ok()
        .unwrap();
    assert!(!sa.is_null());
    let (mut lb, mut ub) = (0i32, -1i32);
    let mut out = Vec::new();
    // SAFETY: owned SAFEARRAY of `IRawElementProviderSimple` pointers.
    unsafe {
        HResult(SafeArrayGetLBound(sa, 1, &mut lb)).ok().unwrap();
        HResult(SafeArrayGetUBound(sa, 1, &mut ub)).ok().unwrap();
        for idx in lb..=ub {
            let mut raw: *mut core::ffi::c_void = ptr::null_mut();
            HResult(SafeArrayGetElement(
                sa,
                &idx,
                ptr::from_mut(&mut raw).cast(),
            ))
            .ok()
            .unwrap();
            let el = ComPtr::<IRawElementProviderSimple>::from_raw(raw).unwrap();
            out.push(prop_bstr(&el, UIA_AutomationIdPropertyId));
        }
        HResult(SafeArrayDestroy(sa)).ok().unwrap();
    }
    out
}

fn supported_selection(tp: &ComPtr<ITextProvider>) -> SupportedTextSelection {
    let mut out = 0;
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (tp.vtbl().SupportedTextSelection)(tp.as_raw(), &mut out) }
        .ok()
        .unwrap();
    out
}

fn set_focus(ctx: &Arc<Context>, id: u64) {
    let frag: ComPtr<IRawElementProviderFragment> = simple_of(ctx, id).cast().unwrap();
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (frag.vtbl().SetFocus)(frag.as_raw()) }
        .ok()
        .unwrap();
}

fn apply_inc(ctx: &Arc<Context>, nodes: Vec<(NodeId, Node)>, focus: NodeId) -> Vec<QueuedEvent> {
    let mut handler = AdapterChangeHandler::new(ctx);
    let mut tree = ctx.write_tree();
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

#[test]
fn root_web_area_nested_controls_and_boundaries() {
    let mut web = box_n(
        Role::RootWebArea,
        "app-root",
        vec![
            NodeId(3),
            NodeId(5),
            NodeId(7),
            NodeId(8),
            NodeId(10),
            NodeId(12),
            NodeId(14),
            NodeId(16),
            NodeId(17),
        ],
    );
    web.add_action(Action::Click);
    let mut toggle_textless = box_n(Role::Button, "toggle-textless", vec![]);
    toggle_textless.set_label("Details");
    toggle_textless.add_action(Action::Click);
    toggle_textless.set_expanded(false);
    let mut toggle_text = box_n(Role::Button, "toggle-text", vec![NodeId(9)]);
    toggle_text.add_action(Action::Click);
    toggle_text.set_expanded(true);

    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::Pane, "shell-pane", vec![NodeId(2)])),
            (NodeId(2), web),
            (NodeId(3), box_n(Role::Paragraph, "p1", vec![NodeId(4)])),
            (NodeId(4), run_n("Before")),
            (
                NodeId(5),
                box_n(Role::MultilineTextInput, "prompt", vec![NodeId(6)]),
            ),
            (NodeId(6), run_n("draft")),
            (NodeId(7), toggle_textless),
            (NodeId(8), toggle_text),
            (NodeId(9), run_n("More")),
            (
                NodeId(10),
                box_n(Role::Document, "preview", vec![NodeId(11)]),
            ),
            (NodeId(11), run_n("md")),
            (NodeId(12), box_n(Role::Terminal, "term", vec![NodeId(13)])),
            (NodeId(13), run_n("$ ls")),
            (
                NodeId(14),
                box_n(Role::EditableComboBox, "model", vec![NodeId(15)]),
            ),
            (NodeId(15), run_n("alpha")),
            (NodeId(16), box_n(Role::ComboBox, "mode", vec![])),
            (NodeId(17), box_n(Role::Paragraph, "p2", vec![NodeId(18)])),
            (NodeId(18), run_n("After")),
        ],
        NodeId(0),
        true,
    );

    let pane_el = simple_of(&ctx, 1);
    assert_eq!(
        prop_i32(&pane_el, UIA_ControlTypePropertyId),
        UIA_PaneControlTypeId
    );
    assert_eq!(
        prop_bstr(&pane_el, UIA_AutomationIdPropertyId),
        "shell-pane"
    );
    let web_el = simple_of(&ctx, 2);
    assert_eq!(
        prop_i32(&web_el, UIA_ControlTypePropertyId),
        UIA_DocumentControlTypeId
    );
    assert!(has_pattern(&web_el, UIA_TextPattern2Id));
    assert!(!has_pattern(&web_el, UIA_ValuePatternId));
    assert!(!has_pattern(&web_el, UIA_InvokePatternId));

    {
        let tree = ctx.read_tree();
        assert_eq!(
            framework_id_for(&tree.node_by_id(NodeId(1)).unwrap(), "Rune", true),
            "Rune"
        );
        assert_eq!(
            framework_id_for(&tree.node_by_id(NodeId(2)).unwrap(), "Rune", true),
            "Chrome"
        );
        assert_eq!(
            framework_id_for(&tree.node_by_id(NodeId(12)).unwrap(), "Rune", true),
            "Rune"
        );
    }

    let tp = tp_of(&ctx, 2);
    assert_eq!(supported_selection(&tp), SupportedTextSelection_Single);
    // SAFETY: in-process COM provider call in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    assert_eq!(text_of(&doc_r), "Before\nMore\nAfter");
    assert_eq!(
        child_aids(&doc_r),
        vec![
            "p1",
            "prompt",
            "toggle-textless",
            "toggle-text",
            "preview",
            "term",
            "model",
            "mode",
            "p2"
        ]
    );

    for (id, aid) in [(5, "prompt"), (14, "model"), (16, "mode")] {
        let tc = tc_of(&ctx, id);
        // SAFETY: in-process COM provider call in unit test.
        let container = unsafe { test_client::text_child_container(&tc) }
            .unwrap()
            .unwrap();
        assert_eq!(
            prop_bstr(&container, UIA_AutomationIdPropertyId),
            "app-root"
        );
        // SAFETY: in-process COM provider call in unit test.
        let tr = unsafe { test_client::text_child_range(&tc) }
            .unwrap()
            .unwrap();
        assert_eq!(text_of(&tr), "");
        assert_eq!(enclosing_aid(&tr), "app-root");
        assert_eq!(child_aids(&tr), vec![aid]);
        assert_eq!(text_of(&rfc(&ctx, &tp, id)), "");
    }

    // Nested edit keeps its own independent TextPattern and hides inner runs from RootWebArea.
    // SAFETY: in-process COM provider call in unit test.
    let prompt_doc = unsafe { test_client::document_range(&tp_of(&ctx, 5)) }.unwrap();
    assert_eq!(text_of(&prompt_doc), "draft");
    let mut raw = ptr::null_mut();
    // SAFETY: in-process COM provider call in unit test.
    assert!(
        unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), simple_of(&ctx, 6).as_raw(), &mut raw) }
            .is_err()
    );

    // Expandable buttons expose both InvokePattern and ExpandCollapsePattern.
    for id in [7, 8] {
        let el = simple_of(&ctx, id);
        assert!(has_pattern(&el, UIA_InvokePatternId));
        assert!(has_pattern(&el, UIA_ExpandCollapsePatternId));
    }
    assert_eq!(text_of(&rfc(&ctx, &tp, 7)), "");
    assert_eq!(text_of(&rfc(&ctx, &tp, 8)), "More");
    assert_eq!(text_of(&rfc(&ctx, &tp, 10)), "");
    assert_eq!(text_of(&rfc(&ctx, &tp, 12)), "");
}

#[test]
fn empty_and_control_only_root_web_area_support_text_ranges() {
    let (ctx, _) = make_ctx(
        vec![
            (
                NodeId(0),
                box_n(Role::Window, "win", vec![NodeId(1), NodeId(2)]),
            ),
            (NodeId(1), box_n(Role::RootWebArea, "empty", vec![])),
            (
                NodeId(2),
                box_n(
                    Role::RootWebArea,
                    "web",
                    vec![NodeId(3), NodeId(4), NodeId(6)],
                ),
            ),
            (NodeId(3), box_n(Role::Button, "only-btn", vec![])),
            (
                NodeId(4),
                box_n(Role::MultilineTextInput, "only-edit", vec![NodeId(5)]),
            ),
            (NodeId(5), run_n("hi")),
            (NodeId(6), box_n(Role::Group, "empty-group", vec![])),
        ],
        NodeId(0),
        true,
    );

    let empty_el = simple_of(&ctx, 1);
    assert!(has_pattern(&empty_el, UIA_TextPattern2Id));
    let empty_tp = tp_of(&ctx, 1);
    assert_eq!(
        supported_selection(&empty_tp),
        SupportedTextSelection_Single
    );
    // SAFETY: in-process COM provider call in unit test.
    let empty_r = unsafe { test_client::document_range(&empty_tp) }.unwrap();
    assert_eq!(text_of(&empty_r), "");
    assert_eq!(enclosing_aid(&empty_r), "empty");
    assert!(child_aids(&empty_r).is_empty());
    let tp2: ComPtr<ITextProvider2> = empty_el.cast().unwrap();
    let (mut active, mut caret_raw) = (0, ptr::null_mut());
    // SAFETY: in-process COM provider call in unit test.
    unsafe { (tp2.vtbl().GetCaretRange)(tp2.as_raw(), &mut active, &mut caret_raw) }
        .ok()
        .unwrap();
    // SAFETY: owned `ITextRangeProvider`.
    assert_eq!(
        text_of(&unsafe { ComPtr::<ITextRangeProvider>::from_raw(caret_raw) }.unwrap()),
        ""
    );

    let tp = tp_of(&ctx, 2);
    // SAFETY: in-process COM provider call in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    let btn_r = rfc(&ctx, &tp, 3);
    assert_eq!(text_of(&btn_r), "");
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(
        unsafe {
            test_client::range_compare_endpoints(
                &doc_r,
                TextPatternRangeEndpoint_Start,
                &btn_r,
                TextPatternRangeEndpoint_Start,
            )
        }
        .unwrap(),
        -1
    );
    let edit_tc = tc_of(&ctx, 4);
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(
        prop_bstr(
            &unsafe { test_client::text_child_container(&edit_tc) }
                .unwrap()
                .unwrap(),
            UIA_AutomationIdPropertyId
        ),
        "web"
    );
    assert_eq!(text_of(&rfc(&ctx, &tp, 4)), "");
    assert_eq!(text_of(&rfc(&ctx, &tp, 6)), "");
}

#[test]
fn scroll_pane_redirects_focus_and_suppresses_upward_focus_event() {
    let (ctx, actions) = make_ctx(
        vec![
            (
                NodeId(0),
                box_n(
                    Role::Window,
                    "win",
                    vec![
                        NodeId(1),
                        NodeId(5),
                        NodeId(7),
                        NodeId(9),
                        NodeId(12),
                        NodeId(14),
                        NodeId(16),
                    ],
                ),
            ),
            (
                NodeId(1),
                focusable_box(Role::ScrollView, "sv-doc", vec![NodeId(2), NodeId(4)]),
            ),
            (
                NodeId(2),
                focusable_box(Role::Document, "doc", vec![NodeId(3)]),
            ),
            (NodeId(3), focusable_box(Role::Button, "inner-btn", vec![])),
            (NodeId(4), box_n(Role::ScrollBar, "sb", vec![])),
            (
                NodeId(5),
                focusable_box(Role::Pane, "pane-web", vec![NodeId(6)]),
            ),
            (NodeId(6), focusable_box(Role::RootWebArea, "web", vec![])),
            (
                NodeId(7),
                focusable_box(Role::ScrollView, "sv-plain", vec![NodeId(8)]),
            ),
            (NodeId(8), box_n(Role::Paragraph, "p", vec![])),
            (
                NodeId(9),
                focusable_box(Role::ScrollView, "sv-multi", vec![NodeId(10), NodeId(11)]),
            ),
            (NodeId(10), focusable_box(Role::Document, "d2", vec![])),
            (NodeId(11), box_n(Role::Button, "sib", vec![])),
            (
                NodeId(12),
                focusable_box(Role::ScrollView, "sv-unfocusable", vec![NodeId(13)]),
            ),
            (NodeId(13), box_n(Role::Document, "d3", vec![])),
            (
                NodeId(14),
                focusable_box(Role::ScrollView, "sv-term", vec![NodeId(15)]),
            ),
            (NodeId(15), focusable_box(Role::Terminal, "term", vec![])),
            (
                NodeId(16),
                focusable_box(Role::ScrollView, "sv-wrap", vec![NodeId(17)]),
            ),
            (NodeId(17), box_n(Role::Group, "g", vec![NodeId(18)])),
            (NodeId(18), focusable_box(Role::Document, "d4", vec![])),
        ],
        NodeId(0),
        true,
    );

    for (id, want) in [
        (1, false),
        (2, true),
        (5, false),
        (6, true),
        (7, true),
        (9, true),
        (12, true),
        (14, true),
        (16, false),
        (18, true),
    ] {
        assert_eq!(
            prop_bool(&simple_of(&ctx, id), UIA_IsKeyboardFocusablePropertyId),
            want,
            "node {id}"
        );
    }

    let take_focus_target = || -> Option<NodeId> {
        let req = actions.lock().unwrap().pop()?;
        assert_eq!(req.action, Action::Focus);
        Some(req.target_node)
    };
    for (target, expected) in [(1, 2), (5, 6), (16, 18), (7, 7), (9, 9), (14, 14)] {
        set_focus(&ctx, target);
        assert_eq!(
            take_focus_target(),
            Some(NodeId(expected)),
            "SetFocus({target})"
        );
    }

    // Focus inside `doc` stays inside `doc` when SetFocus targets `sv-doc`.
    apply_inc(&ctx, vec![], NodeId(3));
    set_focus(&ctx, 1);
    assert_eq!(take_focus_target(), None);

    // Moving focus upward from `inner-btn` onto wrapper `sv-doc` suppresses AutomationFocusChanged.
    let evs = apply_inc(&ctx, vec![], NodeId(1));
    assert!(!evs.iter().any(|e| matches!(
        e,
        QueuedEvent::Simple { event_id, .. } if *event_id == UIA_AutomationFocusChangedEventId
    )));

    // Calling SetFocus on the currently focused bare wrapper escapes down into `doc`.
    set_focus(&ctx, 1);
    assert_eq!(take_focus_target(), Some(NodeId(2)));
}

#[test]
fn stale_document_ranges_reanchor_while_root_alive_and_fail_when_removed() {
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (
                NodeId(1),
                box_n(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(5)]),
            ),
            (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
            (NodeId(3), run_n("Hello world")),
            (NodeId(4), box_n(Role::Button, "btn", vec![])),
            (NodeId(5), box_n(Role::Paragraph, "p2", vec![NodeId(6)])),
            (NodeId(6), run_n("Second line")),
        ],
        NodeId(0),
        true,
    );

    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM provider call in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    let run_r = rfc(&ctx, &tp, 2);
    let mid_r = clone_r(&run_r);
    let mut trimmed = 0i32;
    // SAFETY: in-process COM provider call in unit test.
    unsafe {
        (mid_r.vtbl().MoveEndpointByUnit)(
            mid_r.as_raw(),
            TextPatternRangeEndpoint_End,
            TextUnit_Character,
            -6,
            &mut trimmed,
        )
    }
    .ok()
    .unwrap();
    assert_eq!(text_of(&mid_r), "Hello");
    let collapsed = clone_r(&run_r);
    let btn_r = rfc(&ctx, &tp, 4);
    let tail_r = rfc(&ctx, &tp, 5);

    // Replace p1's TextRun with a new shorter node ID, remove `btn`, shrink p2's run in place.
    apply_inc(
        &ctx,
        vec![
            (
                NodeId(1),
                box_n(Role::Document, "doc", vec![NodeId(2), NodeId(5)]),
            ),
            (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(30)])),
            (NodeId(30), run_n("Hi")),
            (NodeId(6), run_n("End")),
        ],
        NodeId(0),
    );

    let collapse = |r: &ComPtr<ITextRangeProvider>,
                    a: TextPatternRangeEndpoint,
                    b: TextPatternRangeEndpoint| {
        // SAFETY: in-process COM provider call in unit test.
        unsafe { test_client::range_move_endpoint_by_range(r, a, r, b) }.unwrap();
    };
    collapse(
        &collapsed,
        TextPatternRangeEndpoint_End,
        TextPatternRangeEndpoint_Start,
    );
    assert_eq!(text_of(&collapsed), "");
    assert_eq!(text_of(&mid_r), "Hi");
    assert_eq!(text_of(&run_r), "Hi\nEnd");
    assert_eq!(text_of(&tail_r), "End");
    assert_eq!(text_of(&doc_r), "Hi\nEnd");
    assert_eq!(enclosing_aid(&btn_r), "doc");
    assert!(child_aids(&btn_r).is_empty());
    assert_eq!(text_of(&btn_r), "");
    collapse(
        &btn_r,
        TextPatternRangeEndpoint_End,
        TextPatternRangeEndpoint_Start,
    );

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert!(
            test_client::range_compare_endpoints(
                &run_r,
                TextPatternRangeEndpoint_Start,
                &tail_r,
                TextPatternRangeEndpoint_End,
            )
            .unwrap()
                <= 0
        );
        assert!(
            test_client::range_compare_endpoints(
                &btn_r,
                TextPatternRangeEndpoint_Start,
                &run_r,
                TextPatternRangeEndpoint_Start,
            )
            .unwrap()
                <= 0
        );
        test_client::range_expand_to_enclosing_unit(&btn_r, TextUnit_Character).unwrap();
        test_client::range_expand_to_enclosing_unit(&doc_r, TextUnit_Document).unwrap();
        let mut moved = 0i32;
        (run_r.vtbl().Move)(run_r.as_raw(), TextUnit_Line, 1, &mut moved)
            .ok()
            .unwrap();
    }
    assert_eq!(child_aids(&doc_r), vec!["p1", "p2"]);

    // Removing the owning Document itself still returns UIA_E_ELEMENTNOTAVAILABLE.
    apply_inc(
        &ctx,
        vec![(NodeId(0), box_n(Role::Window, "win", vec![]))],
        NodeId(0),
    );
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(
            test_client::range_get_text(&run_r, -1).map(|_| ()),
            Err(element_not_available())
        );
        assert_eq!(
            test_client::range_get_text(&btn_r, -1).map(|_| ()),
            Err(element_not_available())
        );
        assert_eq!(
            test_client::range_move_endpoint_by_range(
                &collapsed,
                TextPatternRangeEndpoint_End,
                &collapsed,
                TextPatternRangeEndpoint_Start,
            ),
            Err(element_not_available())
        );
    }
}

#[test]
fn root_web_area_browse_mode_line_steps_through_all_embedded_controls_and_self_rfc() {
    let mut btn_lead1 = box_n(Role::Button, "lead-1", vec![]);
    btn_lead1.set_label("Menu");
    let mut btn_lead2 = box_n(Role::Button, "lead-2", vec![]);
    btn_lead2.set_label("Sidebar");
    let mut btn_mid = box_n(Role::Button, "mid-btn", vec![]);
    btn_mid.set_label("Read 1 file");
    let mut prompt = box_n(Role::MultilineTextInput, "prompt", vec![]);
    prompt.set_label("Prompt");
    let mut send = box_n(Role::Button, "send", vec![]);
    send.set_label("Send");
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (
                NodeId(1),
                box_n(Role::RootWebArea, "doc", vec![NodeId(2), NodeId(5), NodeId(7), NodeId(8), NodeId(10)]),
            ),
            (NodeId(2), box_n(Role::Banner, "banner", vec![NodeId(3), NodeId(4)])),
            (NodeId(3), btn_lead1),
            (NodeId(4), btn_lead2),
            (NodeId(5), box_n(Role::Paragraph, "p1", vec![NodeId(6)])),
            (NodeId(6), run_n("First")),
            (NodeId(7), btn_mid),
            (NodeId(8), box_n(Role::Paragraph, "p2", vec![NodeId(9)])),
            (NodeId(9), run_n("Last")),
            (NodeId(10), box_n(Role::Form, "composer", vec![NodeId(11), NodeId(12)])),
            (NodeId(11), prompt),
            (NodeId(12), send),
        ],
        NodeId(1),
        true,
    );
    let tp = tp_of(&ctx, 1);
    let move_line = |r: &ComPtr<ITextRangeProvider>, count: i32| -> i32 {
        let mut moved = 0i32;
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (r.vtbl().Move)(r.as_raw(), TextUnit_Line, count, &mut moved) }.ok().unwrap();
        moved
    };
    let collapse = |r: &ComPtr<ITextRangeProvider>, to_end: bool| {
        let (src, dst) = if to_end {
            (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End)
        } else {
            (TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start)
        };
        // SAFETY: in-process COM provider call in unit test.
        unsafe { test_client::range_move_endpoint_by_range(r, src, r, dst) }.unwrap();
    };
    let expand_line = |r: &ComPtr<ITextRangeProvider>| {
        // SAFETY: in-process COM provider call in unit test.
        unsafe { test_client::range_expand_to_enclosing_unit(r, TextUnit_Line) }.unwrap();
    };

    // Ctrl+Home collapses DocumentRange to DocStart; RangeFromChild(enclosing == doc) must return
    // the full DocumentRange instead of E_INVALIDARG (NVDA UIAControlQuicknavIterator).
    // SAFETY: in-process COM provider calls in unit test.
    let doc_r = unsafe { test_client::document_range(&tp) }.unwrap();
    let start_r = clone_r(&doc_r);
    collapse(&start_r, false);
    assert_eq!(enclosing_aid(&start_r), "doc");
    let self_r = rfc(&ctx, &tp, 1);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(test_client::range_compare_endpoints(&self_r, TextPatternRangeEndpoint_Start, &doc_r, TextPatternRangeEndpoint_Start).unwrap(), 0);
        assert_eq!(test_client::range_compare_endpoints(&self_r, TextPatternRangeEndpoint_End, &doc_r, TextPatternRangeEndpoint_End).unwrap(), 0);
    }

    // Embedded-only Form landmark (composer) must be non-collapsed and enclose composer.
    let form_r = rfc(&ctx, &tp, 10);
    // SAFETY: in-process COM provider call in unit test.
    assert_eq!(unsafe { test_client::range_compare_endpoints(&form_r, TextPatternRangeEndpoint_Start, &form_r, TextPatternRangeEndpoint_End) }.unwrap(), -1);
    assert_eq!(enclosing_aid(&form_r), "composer");

    let element_at = |r: &ComPtr<ITextRangeProvider>| -> String {
        let kids = child_aids(r);
        if kids.len() == 1 { kids.into_iter().next().unwrap() } else { enclosing_aid(r) }
    };
    // Forward DownArrow simulation from DocStart visits every leading, interior, and trailing item.
    let cur = clone_r(&start_r);
    let mut visited = Vec::new();
    for _ in 0..10 {
        let probe = clone_r(&cur);
        expand_line(&probe);
        visited.push(element_at(&probe));
        expand_line(&cur);
        collapse(&cur, false);
        let moved = move_line(&cur, 1);
        let after = clone_r(&cur);
        expand_line(&after);
        if moved == 0 || (element_at(&after) == *visited.last().unwrap() && visited.len() >= 6) {
            break;
        }
    }
    assert_eq!(visited, vec!["lead-1", "lead-2", "p1", "mid-btn", "p2", "prompt", "send"]);

    // Backward UpArrow simulation from Ctrl+End (DocEnd) expands to `send` and walks back to `lead-1`.
    let end_r = clone_r(&doc_r);
    collapse(&end_r, true);
    let probe_end = clone_r(&end_r);
    expand_line(&probe_end);
    assert_eq!(element_at(&probe_end), "send");

    let back = clone_r(&end_r);
    let mut rev = Vec::new();
    for _ in 0..10 {
        let probe = clone_r(&back);
        expand_line(&probe);
        rev.push(element_at(&probe));
        expand_line(&back);
        collapse(&back, false);
        if move_line(&back, -1) == 0 {
            break;
        }
    }
    assert_eq!(rev, vec!["send", "prompt", "p2", "mid-btn", "p1", "lead-2", "lead-1"]);

    // NVDA `readUnit=line` quick-nav (`collapse() + move(Line, 1, endPoint="end")`) on `prompt`
    // and on the final control `send` must remain non-collapsed (never speak "blank").
    for id in [11u64, 12u64] {
        let field = rfc(&ctx, &tp, id);
        let info = clone_r(&field);
        collapse(&info, false);
        let tmp = clone_r(&info);
        assert_eq!(move_line(&tmp, 1), 1, "id {id}");
        // SAFETY: in-process COM provider calls in unit test.
        unsafe {
            test_client::range_move_endpoint_by_range(&info, TextPatternRangeEndpoint_End, &tmp, TextPatternRangeEndpoint_End).unwrap();
            if test_client::range_compare_endpoints(&info, TextPatternRangeEndpoint_End, &field, TextPatternRangeEndpoint_End).unwrap() > 0 {
                test_client::range_move_endpoint_by_range(&info, TextPatternRangeEndpoint_End, &field, TextPatternRangeEndpoint_End).unwrap();
            }
            assert_eq!(test_client::range_compare_endpoints(&info, TextPatternRangeEndpoint_Start, &info, TextPatternRangeEndpoint_End).unwrap(), -1, "id {id}");
        }
    }
}

#[test]
fn control_only_root_web_area_steps_across_embedded_controls_by_line() {
    let mut b1 = box_n(Role::Button, "b1", vec![]);
    b1.set_label("One");
    let mut b2 = box_n(Role::Button, "b2", vec![]);
    b2.set_label("Two");
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::RootWebArea, "doc", vec![NodeId(2), NodeId(3)])),
            (NodeId(2), b1),
            (NodeId(3), b2),
        ],
        NodeId(1),
        true,
    );
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        let doc_r = test_client::document_range(&tp).unwrap();
        let cur = clone_r(&doc_r);
        test_client::range_move_endpoint_by_range(&cur, TextPatternRangeEndpoint_End, &cur, TextPatternRangeEndpoint_Start).unwrap();
        let p = clone_r(&cur);
        test_client::range_expand_to_enclosing_unit(&p, TextUnit_Line).unwrap();
        assert_eq!(enclosing_aid(&p), "b1");
        let mut moved = 0i32;
        (cur.vtbl().Move)(cur.as_raw(), TextUnit_Line, 1, &mut moved).ok().unwrap();
        assert_eq!(moved, 1);
        assert_eq!(enclosing_aid(&cur), "b2");
        let mut back = 0i32;
        (cur.vtbl().Move)(cur.as_raw(), TextUnit_Line, -1, &mut back).ok().unwrap();
        assert_eq!(back, -1);
        assert_eq!(enclosing_aid(&cur), "b1");
    }
}
#[test]
fn root_web_area_word_expand_starts_at_new_block_without_crossing_embedded_buttons() {
    let mut copy = box_n(Role::Button, "copy", vec![]);
    copy.set_label("Copy message");
    let mut trigger = box_n(Role::Button, "trigger", vec![]);
    trigger.set_label("Explored 1 file");
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::RootWebArea, "doc", vec![NodeId(2), NodeId(4), NodeId(5), NodeId(7), NodeId(8)])),
            (NodeId(2), box_n(Role::Paragraph, "p1", vec![NodeId(3)])),
            (NodeId(3), run_n("Why?")),
            (NodeId(4), copy),
            (NodeId(5), box_n(Role::Heading, "h3", vec![NodeId(6)])),
            (NodeId(6), run_n("Response")),
            (NodeId(7), trigger),
            (NodeId(8), box_n(Role::Paragraph, "p2", vec![NodeId(9)])),
            (NodeId(9), {
                let mut r = run_n("The sidebar store");
                // Match `positioned.rs` (`chunk_idx == 0` omits leading `0`).
                r.set_word_starts(vec![4, 12]);
                r
            }),
        ],
        NodeId(1),
        true,
    );
    let tp = tp_of(&ctx, 1);
    let r = rfc(&ctx, &tp, 8);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(&r, TextPatternRangeEndpoint_End, &r, TextPatternRangeEndpoint_Start).unwrap();
        let ew = clone_r(&r);
        test_client::range_expand_to_enclosing_unit(&ew, TextUnit_Word).unwrap();
        assert_eq!(text_of(&ew), "The ");
        assert_eq!(enclosing_aid(&ew), "p2");
        let mut moved = 0i32;
        (r.vtbl().Move)(r.as_raw(), TextUnit_Word, 1, &mut moved).ok().unwrap();
        assert_eq!(moved, 1);
        test_client::range_expand_to_enclosing_unit(&r, TextUnit_Word).unwrap();
        assert_eq!(text_of(&r), "sidebar ");
        assert_eq!(enclosing_aid(&r), "p2");
    }
}

#[test]
fn root_web_area_excludes_bare_unnamed_groups_but_keeps_named_and_interactive_groups() {
    let mut named = box_n(Role::Group, "named-grp", vec![NodeId(4)]);
    named.set_label("Composer");
    let mut bare_clip = box_n(Role::Group, "bare-clip", vec![NodeId(3)]);
    bare_clip.set_clips_children();
    bare_clip.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    let mut btn = box_n(Role::Button, "btn", vec![]);
    btn.set_label("Send");
    let mut outside_bare = box_n(Role::Group, "outside-bare", vec![]);
    outside_bare.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0));
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1), NodeId(5)])),
            (NodeId(1), box_n(Role::RootWebArea, "doc", vec![NodeId(2)])),
            (NodeId(2), bare_clip),
            (NodeId(3), named),
            (NodeId(4), btn),
            (NodeId(5), outside_bare),
        ],
        NodeId(1),
        true,
    );
    let tree = ctx.read_tree();
    let doc = tree.node_by_id(NodeId(1)).unwrap();
    let kids: Vec<_> = doc.filtered_children(&crate::common_filter).map(|n| n.id()).collect();
    assert_eq!(kids, vec![NodeId(3)]);
    assert_eq!(crate::common_filter(&tree.node_by_id(NodeId(2)).unwrap()), crate::FilterResult::ExcludeNode);
    assert_eq!(crate::common_filter(&tree.node_by_id(NodeId(5)).unwrap()), crate::FilterResult::Include);
}

#[test]
fn text_input_placeholder_change_updates_value_without_emitting_help_text_event() {
    let mut edit = focusable_box(Role::MultilineTextInput, "prompt", vec![]);
    edit.set_label("Prompt");
    edit.set_placeholder("Ask anything");
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::RootWebArea, "doc", vec![NodeId(2)])),
            (NodeId(2), edit),
        ],
        NodeId(2),
        true,
    );
    let mut edit2 = focusable_box(Role::MultilineTextInput, "prompt", vec![]);
    edit2.set_label("Prompt");
    edit2.set_placeholder("Add follow-up");
    let queue = apply_inc(&ctx, vec![(NodeId(2), edit2)], NodeId(2));
    assert!(
        !queue.iter().any(|ev| matches!(ev, QueuedEvent::PropertyChanged { property_id, .. } if *property_id == rune_win32::Win32::UI::Accessibility::UIA_HelpTextPropertyId)),
        "placeholder change on text input should not emit HelpText PropertyChangedEvent"
    );
    let el = simple_of(&ctx, 2);
    assert_eq!(prop_bstr(&el, rune_win32::Win32::UI::Accessibility::UIA_HelpTextPropertyId), "Add follow-up");
}

#[test]
fn non_focusable_container_omits_invoke_pattern() {
    let mut bg = box_n(Role::Group, "bg", vec![]);
    bg.add_action(Action::Click);
    let mut region = box_n(Role::Region, "reg", vec![]);
    region.add_action(Action::Click);
    let mut menu = box_n(Role::Menu, "menu", vec![]);
    menu.add_action(Action::Click);
    let mut btn = box_n(Role::Button, "btn", vec![]);
    btn.add_action(Action::Click);
    let mut foc_grp = focusable_box(Role::Group, "fg", vec![]);
    foc_grp.add_action(Action::Click);
    let (ctx, _) = make_ctx(
        vec![
            (NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), box_n(Role::RootWebArea, "doc", vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)])),
            (NodeId(2), bg),
            (NodeId(3), region),
            (NodeId(4), menu),
            (NodeId(5), btn),
            (NodeId(6), foc_grp),
        ],
        NodeId(5),
        true,
    );
    assert!(!has_pattern(&simple_of(&ctx, 2), UIA_InvokePatternId));
    assert!(!has_pattern(&simple_of(&ctx, 3), UIA_InvokePatternId));
    assert!(!has_pattern(&simple_of(&ctx, 4), UIA_InvokePatternId));
    assert!(has_pattern(&simple_of(&ctx, 5), UIA_InvokePatternId));
    assert!(has_pattern(&simple_of(&ctx, 6), UIA_InvokePatternId));
}
