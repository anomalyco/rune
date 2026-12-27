//! Unit tests for Windows UIA Document `TextPattern` slice 2 (`ITextChildProvider`, `StyleId`,
//! `IsReadOnly`, `FindAttribute`, `FindText`, and `Role::RootWebArea` text-range parity).

#![allow(non_upper_case_globals)]

use core::ptr;
use std::sync::Arc;

use rune_core::com::{BStr, ComPtr, Variant};
use rune_win32::Win32::{
    System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4, VT_UNKNOWN},
    UI::Accessibility::*,
};

use crate::roles::ListStyle;
use crate::text::WeakPosition;
use crate::{
    A11yTree, ActionRequest, Node, NodeId, Rect, Role, TextSelection, TreeId, TreeInfo, TreeUpdate,
    UpdateKind,
};

use super::com::{
    IRawElementProviderSimple, ITextChildProvider, ITextProvider, ITextRangeProvider, test_client,
};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};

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

fn text_run(s: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(s.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    n
}

fn container(role: Role, key: &str, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(role);
    n.set_author_id(key);
    n.set_children(children);
    n.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    n
}

fn simple_of(ctx: &Arc<Context>, id: NodeId) -> ComPtr<IRawElementProviderSimple> {
    ctx.get_or_create_platform_node(id).unwrap().into_simple()
}

fn text_provider_of(ctx: &Arc<Context>, id: NodeId) -> ComPtr<ITextProvider> {
    let simple = simple_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::get_pattern_provider(&simple, UIA_TextPatternId) }
        .unwrap()
        .expect("expected TextPattern")
        .cast::<ITextProvider>()
        .unwrap()
}

fn doc_range(ctx: &Arc<Context>, id: NodeId) -> ComPtr<ITextRangeProvider> {
    let tp = text_provider_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::document_range(&tp) }.unwrap()
}

fn text_child_of(ctx: &Arc<Context>, id: NodeId) -> Option<ComPtr<ITextChildProvider>> {
    let simple = simple_of(ctx, id);
    // SAFETY: in-process COM provider call in unit test.
    let unk = unsafe { test_client::get_pattern_provider(&simple, UIA_TextChildPatternId) }.unwrap()?;
    Some(unk.cast::<ITextChildProvider>().unwrap())
}

fn range_text(r: &ComPtr<ITextRangeProvider>) -> String {
    // SAFETY: in-process COM provider call in unit test.
    unsafe { test_client::range_get_text(r, -1) }.unwrap().to_string_lossy()
}

fn automation_id(el: &ComPtr<IRawElementProviderSimple>) -> String {
    // SAFETY: in-process COM provider call in unit test.
    let val: Variant = unsafe { test_client::get_property_value(el, UIA_AutomationIdPropertyId) }.unwrap();
    assert_eq!(val.vt(), VT_BSTR);
    // SAFETY: `vt() == VT_BSTR`; `ManuallyDrop` borrows `bstrVal` owned by `val`.
    let bstr = unsafe {
        core::mem::ManuallyDrop::new(BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal))
    };
    bstr.to_string_lossy()
}

fn attr_i32(r: &ComPtr<ITextRangeProvider>, id: UIA_TEXTATTRIBUTE_ID) -> i32 {
    // SAFETY: in-process COM provider call in unit test.
    let val = unsafe { test_client::range_get_attribute_value(r, id) }.unwrap();
    assert_eq!(val.vt(), VT_I4);
    // SAFETY: `vt() == VT_I4`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.lVal }
}

fn attr_bool(r: &ComPtr<ITextRangeProvider>, id: UIA_TEXTATTRIBUTE_ID) -> bool {
    // SAFETY: in-process COM provider call in unit test.
    let val = unsafe { test_client::range_get_attribute_value(r, id) }.unwrap();
    assert_eq!(val.vt(), VT_BOOL);
    // SAFETY: `vt() == VT_BOOL`.
    unsafe { val.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0 }
}

fn find_attr_text(
    r: &ComPtr<ITextRangeProvider>,
    id: UIA_TEXTATTRIBUTE_ID,
    val: VARIANT,
    backward: bool,
) -> Option<String> {
    // SAFETY: in-process COM provider call in unit test.
    let hit = unsafe { test_client::range_find_attribute(r, id, val, backward) }.unwrap()?;
    Some(range_text(&hit))
}

fn find_str(
    r: &ComPtr<ITextRangeProvider>,
    needle: &str,
    backward: bool,
    ignore_case: bool,
) -> Option<String> {
    let b = BStr::new(needle).unwrap();
    // SAFETY: in-process COM provider call in unit test; `b` stays alive for the call.
    let hit = unsafe { test_client::range_find_text(r, b.as_raw(), backward, ignore_case) }.unwrap()?;
    Some(range_text(&hit))
}

#[test]
fn text_child_pattern_and_root_web_area_parity() {
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1), NodeId(10), NodeId(20)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)])),
        (NodeId(2), container(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), text_run("hello")),
        (NodeId(4), container(Role::Button, "btn-in-doc", vec![NodeId(5)])),
        (NodeId(5), text_run("click")),
        (NodeId(6), container(Role::Document, "empty-inner", vec![NodeId(7)])),
        (NodeId(7), container(Role::Button, "btn-in-empty-inner", vec![])),
        (NodeId(10), container(Role::Button, "outside-btn", vec![])),
        (NodeId(20), container(Role::RootWebArea, "web-root", vec![NodeId(21)])),
        (NodeId(21), container(Role::Paragraph, "web-p", vec![NodeId(22)])),
        (NodeId(22), text_run("web")),
    ]);

    // Root document, RootWebArea, and outside button do not expose TextChildPattern.
    assert!(text_child_of(&ctx, NodeId(1)).is_none());
    assert!(text_child_of(&ctx, NodeId(20)).is_none());
    assert!(text_child_of(&ctx, NodeId(10)).is_none());

    // Descendant of an empty nested document stays scoped to `empty-inner` (never leaks to `doc`).
    let inner_child = text_child_of(&ctx, NodeId(7)).unwrap();
    // SAFETY: in-process COM provider call in unit test.
    let ic = unsafe { test_client::text_child_container(&inner_child) }.unwrap().unwrap();
    assert_eq!(automation_id(&ic), "empty-inner");
    // SAFETY: in-process COM provider call in unit test.
    let ir = unsafe { test_client::text_child_range(&inner_child) }.unwrap().unwrap();
    assert_eq!(range_text(&ir), "");

    // QueryInterface directly on canonical slot-0 succeeds for ITextChildProvider.
    let p1_simple = simple_of(&ctx, NodeId(2));
    let p1_child = p1_simple.cast::<ITextChildProvider>().unwrap();
    // SAFETY: in-process COM provider call in unit test.
    let c = unsafe { test_client::text_child_container(&p1_child) }.unwrap().unwrap();
    assert_eq!(automation_id(&c), "doc");
    // SAFETY: in-process COM provider call in unit test.
    let r = unsafe { test_client::text_child_range(&p1_child) }.unwrap().unwrap();
    assert_eq!(range_text(&r), "hello");

    // GetPatternProvider(UIA_TextChildPatternId) works for button inside Document and RootWebArea child.
    let btn_child = text_child_of(&ctx, NodeId(4)).unwrap();
    // SAFETY: in-process COM provider call in unit test.
    let bc = unsafe { test_client::text_child_container(&btn_child) }.unwrap().unwrap();
    assert_eq!(automation_id(&bc), "doc");

    let web_child = text_child_of(&ctx, NodeId(21)).unwrap();
    // SAFETY: in-process COM provider call in unit test.
    let wc = unsafe { test_client::text_child_container(&web_child) }.unwrap().unwrap();
    assert_eq!(automation_id(&wc), "web-root");
    assert_eq!(range_text(&doc_range(&ctx, NodeId(20))), "web");
    assert!(attr_bool(&doc_range(&ctx, NodeId(1)), UIA_IsReadOnlyAttributeId));
    assert!(attr_bool(&doc_range(&ctx, NodeId(20)), UIA_IsReadOnlyAttributeId));
}

#[test]
fn style_id_and_find_attribute_forward_backward_and_miss() {
    let mut nodes = vec![(NodeId(0), container(Role::Window, "win", vec![NodeId(1)]))];
    let mut doc_children = Vec::new();
    let mut next_id = 2u64;
    for lvl in 0..6usize {
        let mut h = container(Role::Heading, &format!("h{}", lvl + 1), vec![NodeId(next_id + 1)]);
        h.set_level(lvl);
        nodes.push((NodeId(next_id), h));
        nodes.push((NodeId(next_id + 1), text_run(&format!("H{}", lvl + 1))));
        doc_children.push(NodeId(next_id));
        next_id += 2;
    }
    // Blockquote
    nodes.push((NodeId(30), container(Role::Blockquote, "bq", vec![NodeId(31)])));
    nodes.push((NodeId(31), text_run("quoted")));
    doc_children.push(NodeId(30));
    // Bulleted list item
    nodes.push((NodeId(32), container(Role::List, "ul", vec![NodeId(33)])));
    nodes.push((NodeId(33), container(Role::ListItem, "li-b", vec![NodeId(34)])));
    nodes.push((NodeId(34), text_run("bullet")));
    doc_children.push(NodeId(32));
    // Numbered list item
    let mut ol = container(Role::List, "ol", vec![NodeId(36)]);
    ol.set_list_style(ListStyle::Numeric);
    nodes.push((NodeId(35), ol));
    nodes.push((NodeId(36), container(Role::ListItem, "li-n", vec![NodeId(37)])));
    nodes.push((NodeId(37), text_run("one")));
    doc_children.push(NodeId(35));
    // Normal paragraph + second H1 at end
    let mut p = container(Role::Paragraph, "p", vec![NodeId(39)]);
    p.set_language("fr-FR");
    nodes.push((NodeId(38), p));
    nodes.push((NodeId(39), text_run("bonjour")));
    doc_children.push(NodeId(38));
    let mut h1_tail = container(Role::Heading, "h1-tail", vec![NodeId(41)]);
    h1_tail.set_level(0);
    nodes.push((NodeId(40), h1_tail));
    nodes.push((NodeId(41), text_run("LastH1")));
    doc_children.push(NodeId(40));
    nodes.push((NodeId(1), container(Role::Document, "doc", doc_children)));

    let ctx = make_context(nodes);
    let full = doc_range(&ctx, NodeId(1));

    // Whole document mixes multiple styles -> UIA mixed sentinel (VT_UNKNOWN).
    // SAFETY: in-process COM provider call in unit test.
    let mixed = unsafe { test_client::range_get_attribute_value(&full, UIA_StyleIdAttributeId) }.unwrap();
    assert_eq!(mixed.vt(), VT_UNKNOWN);

    // Individual child ranges report expected StyleId constants.
    for (lvl, expected) in [
        StyleId_Heading1,
        StyleId_Heading2,
        StyleId_Heading3,
        StyleId_Heading4,
        StyleId_Heading5,
        StyleId_Heading6,
    ]
    .into_iter()
    .enumerate()
    {
        let tc = text_child_of(&ctx, NodeId(2 + (lvl as u64) * 2)).unwrap();
        // SAFETY: in-process COM provider call in unit test.
        let r = unsafe { test_client::text_child_range(&tc) }.unwrap().unwrap();
        assert_eq!(attr_i32(&r, UIA_StyleIdAttributeId), expected);
    }
    for (id, expected) in [
        (NodeId(30), StyleId_Quote),
        (NodeId(38), StyleId_Normal),
        (NodeId(33), StyleId_BulletedList),
        (NodeId(36), StyleId_NumberedList),
    ] {
        let tc = text_child_of(&ctx, id).unwrap();
        // SAFETY: in-process COM provider call in unit test.
        let r = unsafe { test_client::text_child_range(&tc) }.unwrap().unwrap();
        assert_eq!(attr_i32(&r, UIA_StyleIdAttributeId), expected);
    }

    // FindAttribute: forward, backward, miss, culture, IsReadOnly.
    assert_eq!(find_attr_text(&full, UIA_StyleIdAttributeId, *Variant::from_i32(StyleId_Heading1).as_raw(), false).as_deref(), Some("H1"));
    assert_eq!(find_attr_text(&full, UIA_StyleIdAttributeId, *Variant::from_i32(StyleId_Heading1).as_raw(), true).as_deref(), Some("LastH1"));
    assert_eq!(find_attr_text(&full, UIA_StyleIdAttributeId, *Variant::from_i32(StyleId_Heading9).as_raw(), false), None);
    assert_eq!(find_attr_text(&full, UIA_CultureAttributeId, *Variant::from_i32(0x040C).as_raw(), false).as_deref(), Some("bonjour"));
    assert!(find_attr_text(&full, UIA_IsReadOnlyAttributeId, *Variant::from_bool(true).as_raw(), false).is_some());
    assert_eq!(find_attr_text(&full, UIA_IsReadOnlyAttributeId, *Variant::from_bool(false).as_raw(), false), None);
}

#[test]
fn find_text_runs_long_text_case_and_unicode_boundaries() {
    // Multi-TextRun document including length-changing Unicode case ('İ', 'ß') and repeated words.
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(3), NodeId(4)])),
        (NodeId(2), text_run("Hel")),
        (NodeId(3), text_run("lo İx Straße ")),
        (NodeId(4), text_run("aaa hello")),
    ]);
    let full = doc_range(&ctx, NodeId(1));

    // Cross-run match, case sensitivity, forward vs backward, overlapping backward, empty, miss.
    assert_eq!(find_str(&full, "Hello", false, false).as_deref(), Some("Hello"));
    assert_eq!(find_str(&full, "hello", false, false).as_deref(), Some("hello"));
    assert_eq!(find_str(&full, "hello", false, true).as_deref(), Some("Hello"));
    assert_eq!(find_str(&full, "hello", true, true).as_deref(), Some("hello"));
    assert_eq!(find_str(&full, "aa", true, false).as_deref(), Some("aa"));
    assert_eq!(find_str(&full, "", false, false), None);
    assert_eq!(find_str(&full, "missing", false, true), None);
    // Null BSTR returns None safely.
    // SAFETY: null BSTR is explicitly permitted and treated as empty.
    assert!(unsafe { test_client::range_find_text(&full, ptr::null(), false, false) }.unwrap().is_none());

    // Unicode length-changing case folding ('İ' and 'ß') maps back to exact original UTF-8 slices.
    assert_eq!(find_str(&full, "İx", false, true).as_deref(), Some("İx"));
    assert_eq!(find_str(&full, "x", false, true).as_deref(), Some("x"));
    assert_eq!(find_str(&full, "i", false, true), None); // must not split 'İ' in half
    assert_eq!(find_str(&full, "STRASSE", false, true).as_deref(), Some("Straße"));
    assert_eq!(find_str(&full, "straße", false, true).as_deref(), Some("Straße"));

    // long_text field search (forward, backward, ignore_case, miss, empty).
    let mut lf = container(Role::MultilineTextInput, "lf", vec![]);
    lf.set_value("Alpha beta ALPHA Straße");
    lf.set_text_selection(TextSelection {
        anchor: WeakPosition { node: NodeId(1), character_index: 0 },
        focus: WeakPosition { node: NodeId(1), character_index: 0 },
    });
    let lctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), lf),
    ]);
    let lfull = doc_range(&lctx, NodeId(1));
    assert_eq!(find_str(&lfull, "alpha", false, true).as_deref(), Some("Alpha"));
    assert_eq!(find_str(&lfull, "alpha", true, true).as_deref(), Some("ALPHA"));
    assert_eq!(find_str(&lfull, "STRASSE", false, true).as_deref(), Some("Straße"));
    assert_eq!(find_str(&lfull, "nope", false, true), None);
    assert_eq!(attr_i32(&lfull, UIA_StyleIdAttributeId), StyleId_Normal);

    // Greek final sigma ('ς' vs 'Σ') case folding matches "ΟΣ" <-> "ος".
    let gctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2)])),
        (NodeId(2), text_run("λόγος")),
    ]);
    let gfull = doc_range(&gctx, NodeId(1));
    assert_eq!(find_str(&gfull, "ΟΣ", false, true).as_deref(), Some("ος"));
    assert_eq!(find_str(&gfull, "ΛΌΓΟΣ", true, true).as_deref(), Some("λόγος"));

    // Unconditional password masking: single-char "a" and repeated "aaa" must not leak plaintext
    // via FindText or GetText (including on matched ranges).
    for (secret, masked) in [
        ("a", "\u{2022}"),
        ("aaa", "\u{2022}\u{2022}\u{2022}"),
        ("s3cr3t", "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"),
    ] {
        let pctx = make_context(vec![
            (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
            (NodeId(1), container(Role::PasswordInput, "pw", vec![NodeId(2)])),
            (NodeId(2), text_run(secret)),
        ]);
        let pfull = doc_range(&pctx, NodeId(1));
        assert_eq!(range_text(&pfull), masked, "GetText on password {secret:?} must return bullets");
        assert_eq!(find_str(&pfull, secret, false, false), None, "password {secret:?} must not match plaintext");
        assert_eq!(find_str(&pfull, "a", false, true), None, "password {secret:?} must not match 'a'");
        assert_eq!(find_str(&pfull, "\u{2022}", false, false).as_deref(), Some("\u{2022}"));
        assert_eq!(find_str(&pfull, masked, false, false).as_deref(), Some(masked));
    }

    // Empty intermediate run of a different style is skipped by both FindAttribute and GetAttributeValue.
    let mut h1a = container(Role::Heading, "h1a", vec![NodeId(3)]);
    h1a.set_level(0);
    let mut h1b = container(Role::Heading, "h1b", vec![NodeId(7)]);
    h1b.set_level(0);
    let ectx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)])),
        (NodeId(2), h1a),
        (NodeId(3), text_run("Part1")),
        (NodeId(4), container(Role::Paragraph, "empty-p", vec![NodeId(5)])),
        (NodeId(5), text_run("")),
        (NodeId(6), h1b),
        (NodeId(7), text_run("Part2")),
    ]);
    let efull = doc_range(&ectx, NodeId(1));
    // SAFETY: in-process COM provider call in unit test.
    let hit = unsafe {
        test_client::range_find_attribute(
            &efull,
            UIA_StyleIdAttributeId,
            *Variant::from_i32(StyleId_Heading1).as_raw(),
            false,
        )
    }
    .unwrap()
    .expect("expected merged Heading1 span across empty paragraph run");
    assert_eq!(range_text(&hit), "Part1\nPart2");
    assert_eq!(attr_i32(&hit, UIA_StyleIdAttributeId), StyleId_Heading1);
}

#[test]
fn get_text_separates_blocks_with_newline_without_splitting_inline_or_soft_wrapped_runs() {
    use rune_core::com::HResult;

    let mut h1 = container(Role::Heading, "h1", vec![NodeId(3)]);
    h1.set_level(0);
    let mut h2 = container(Role::Heading, "h2", vec![NodeId(5)]);
    h2.set_level(1);
    let mut linked_a = text_run("Join");
    linked_a.set_next_on_line(NodeId(21));
    let mut linked_b = text_run("ed");
    linked_b.set_previous_on_line(NodeId(19));

    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            container(
                Role::Document,
                "doc",
                vec![
                    NodeId(2),
                    NodeId(4),
                    NodeId(6),
                    NodeId(9),
                    NodeId(12),
                    NodeId(14),
                    NodeId(16),
                    NodeId(18),
                    NodeId(20),
                ],
            ),
        ),
        (NodeId(2), h1),
        (NodeId(3), text_run("Reply Heading")),
        (NodeId(4), h2),
        (NodeId(5), text_run("Sub Heading")),
        (NodeId(6), container(Role::List, "ol", vec![NodeId(7)])),
        (NodeId(7), container(Role::ListItem, "li", vec![NodeId(8)])),
        (NodeId(8), container(Role::Label, "li-lbl", vec![NodeId(22)])),
        (NodeId(22), text_run("First ordered item")),
        (NodeId(9), container(Role::Label, "wrap", vec![NodeId(10), NodeId(11)])),
        (NodeId(10), text_run("Soft wrap ")),
        (NodeId(11), text_run("continues")),
        (NodeId(12), container(Role::Label, "br", vec![NodeId(13)])),
        (NodeId(13), text_run("Explicit break\n")),
        (NodeId(14), container(Role::Label, "after", vec![NodeId(15)])),
        (NodeId(15), text_run("After break")),
        (NodeId(16), container(Role::Paragraph, "p", vec![NodeId(23), NodeId(17)])),
        (NodeId(23), text_run("See ")),
        (NodeId(17), container(Role::Link, "lnk", vec![NodeId(24)])),
        (NodeId(24), text_run("docs")),
        (NodeId(18), container(Role::Label, "la", vec![NodeId(19)])),
        (NodeId(19), linked_a),
        (NodeId(20), container(Role::Label, "lb", vec![NodeId(21)])),
        (NodeId(21), linked_b),
    ]);

    let full = doc_range(&ctx, NodeId(1));
    assert_eq!(
        range_text(&full),
        "Reply Heading\nSub Heading\nFirst ordered item\nSoft wrap continues\nExplicit break\nAfter break\nSee docs\nJoined",
    );

    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(test_client::range_get_text(&full, -2).err(), Some(HResult::E_INVALIDARG));
        assert_eq!(test_client::range_get_text(&full, 0).unwrap().to_string_lossy(), "");
        assert_eq!(test_client::range_get_text(&full, 13).unwrap().to_string_lossy(), "Reply Heading");
        assert_eq!(test_client::range_get_text(&full, 14).unwrap().to_string_lossy(), "Reply Heading\n");
        assert_eq!(test_client::range_get_text(&full, 15).unwrap().to_string_lossy(), "Reply Heading\nS");
        let h1_child = text_child_of(&ctx, NodeId(2)).unwrap();
        let h1_range = test_client::text_child_range(&h1_child).unwrap().unwrap();
        assert_eq!(range_text(&h1_range), "Reply Heading");
    }
}

#[test]
fn live_region_name_strips_trailing_zwsp_while_preserving_repeat_notifications() {
    use super::changes::AdapterChangeHandler;
    use super::util::QueuedEvent;
    use crate::Live;
    use rune_win32::Win32::System::Variant::VT_EMPTY;

    let name_of = |ctx: &Arc<Context>, id: NodeId| -> Option<String> {
        let el = simple_of(ctx, id);
        // SAFETY: in-process COM provider call in unit test.
        let val: Variant = unsafe { test_client::get_property_value(&el, UIA_NamePropertyId) }.unwrap();
        match val.vt() {
            VT_EMPTY => None,
            VT_BSTR => {
                // SAFETY: `vt() == VT_BSTR`; `ManuallyDrop` borrows `bstrVal` owned by `val`.
                let b = unsafe {
                    core::mem::ManuallyDrop::new(BStr::from_raw(val.as_raw().Anonymous.Anonymous.Anonymous.bstrVal))
                };
                Some(b.to_string_lossy())
            }
            other => panic!("unexpected VT {other}"),
        }
    };
    let apply = |ctx: &Arc<Context>, node: Node| -> Vec<QueuedEvent> {
        let mut handler = AdapterChangeHandler::new(ctx);
        let mut tree = ctx.write_tree();
        tree.apply_update(
            TreeUpdate {
                nodes: vec![(NodeId(1), node)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Incremental,
            },
            &mut handler,
        );
        handler.finish(&tree);
        handler.queue
    };

    let mut status = Node::new(Role::Status);
    status.set_live(Live::Assertive);
    status.set_label("Disk full\u{200B}");
    let mut only_zwsp = Node::new(Role::Status);
    only_zwsp.set_live(Live::Polite);
    only_zwsp.set_label("\u{200B}");
    let mut non_live = Node::new(Role::Label);
    non_live.set_live(Live::Off);
    // `Role::Label` has `label_comes_from_value() == true`, so its UIA `Name` reads `value`.
    non_live.set_value("Keep\u{200B}");
    let mut non_live_status = Node::new(Role::Status);
    non_live_status.set_live(Live::Off);
    non_live_status.set_label("Keep status\u{200B}");

    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)])),
        (NodeId(1), status),
        (NodeId(2), only_zwsp),
        (NodeId(3), non_live),
        (NodeId(4), non_live_status),
    ]);

    assert_eq!(name_of(&ctx, NodeId(1)).as_deref(), Some("Disk full"));
    assert_eq!(name_of(&ctx, NodeId(2)), None);
    assert_eq!(name_of(&ctx, NodeId(3)).as_deref(), Some("Keep\u{200B}"));
    assert_eq!(name_of(&ctx, NodeId(4)).as_deref(), Some("Keep status\u{200B}"));

    for raw in ["Disk full", "Disk full\u{200B}"] {
        let mut next = Node::new(Role::Status);
        next.set_live(Live::Assertive);
        next.set_label(raw);
        let events = apply(&ctx, next);
        let notifs: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                QueuedEvent::Notification { display_string, .. } => Some(display_string.to_string_lossy()),
                _ => None,
            })
            .collect();
        assert_eq!(notifs, vec!["Disk full"], "raw={raw:?} must still raise clean notification");
        assert!(
            !events.iter().any(|e| matches!(e, QueuedEvent::PropertyChanged { property_id: UIA_NamePropertyId, .. })),
            "raw={raw:?} must not emit spurious ZWSP Name PropertyChanged",
        );
        assert_eq!(name_of(&ctx, NodeId(1)).as_deref(), Some("Disk full"));
    }
}

#[test]
fn get_text_keeps_inline_code_together_and_separates_code_blocks() {
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            container(
                Role::Document,
                "doc",
                vec![
                    NodeId(2),
                    NodeId(7),
                    NodeId(12),
                    NodeId(14),
                    NodeId(16),
                    NodeId(23),
                    NodeId(28),
                    NodeId(34),
                    NodeId(38),
                    NodeId(42),
                    NodeId(46),
                    NodeId(50),
                ],
            ),
        ),
        (
            NodeId(2),
            container(
                Role::Paragraph,
                "p-inline",
                vec![NodeId(3), NodeId(4), NodeId(6)],
            ),
        ),
        (NodeId(3), text_run("Use ")),
        (NodeId(4), container(Role::Code, "c-p", vec![NodeId(5)])),
        (NodeId(5), text_run("foo")),
        (NodeId(6), text_run(" here")),
        (
            NodeId(7),
            container(
                Role::Label,
                "lbl-inline",
                vec![NodeId(8), NodeId(9), NodeId(11)],
            ),
        ),
        (NodeId(8), text_run("Use ")),
        (NodeId(9), container(Role::Code, "c-l", vec![NodeId(10)])),
        (NodeId(10), text_run("foo")),
        (NodeId(11), text_run(" here")),
        (
            NodeId(12),
            container(Role::Code, "c-block", vec![NodeId(13)]),
        ),
        (NodeId(13), text_run("fn main() {}")),
        (
            NodeId(14),
            container(Role::Code, "c-block-2", vec![NodeId(15)]),
        ),
        (NodeId(15), text_run("let x = 1;")),
        (
            NodeId(16),
            container(
                Role::Blockquote,
                "bq",
                vec![NodeId(17), NodeId(19), NodeId(21)],
            ),
        ),
        (
            NodeId(17),
            container(Role::Paragraph, "bq-p", vec![NodeId(18)]),
        ),
        (NodeId(18), text_run("Quote")),
        (NodeId(19), container(Role::Code, "bq-c1", vec![NodeId(20)])),
        (NodeId(20), text_run("echo hi")),
        (NodeId(21), container(Role::Code, "bq-c2", vec![NodeId(22)])),
        (NodeId(22), text_run("echo bye")),
        (
            NodeId(23),
            container(Role::GenericContainer, "gen", vec![NodeId(24), NodeId(26)]),
        ),
        (NodeId(24), container(Role::Code, "g-c1", vec![NodeId(25)])),
        (NodeId(25), text_run("a = 1")),
        (NodeId(26), container(Role::Code, "g-c2", vec![NodeId(27)])),
        (NodeId(27), text_run("b = 2")),
        (
            NodeId(28),
            container(
                Role::Paragraph,
                "p-link-code",
                vec![NodeId(29), NodeId(30), NodeId(33)],
            ),
        ),
        (NodeId(29), text_run("See ")),
        (NodeId(30), container(Role::Link, "lnk-c", vec![NodeId(31)])),
        (NodeId(31), container(Role::Code, "c-lnk", vec![NodeId(32)])),
        (NodeId(32), text_run("bar")),
        (NodeId(33), text_run(" now")),
        (
            NodeId(34),
            container(Role::Heading, "h-code", vec![NodeId(35), NodeId(36)]),
        ),
        (NodeId(35), text_run("Call ")),
        (NodeId(36), container(Role::Code, "c-h", vec![NodeId(37)])),
        (NodeId(37), text_run("baz")),
        (
            NodeId(38),
            container(Role::ListItem, "li-code", vec![NodeId(39), NodeId(40)]),
        ),
        (NodeId(39), text_run("Run ")),
        (NodeId(40), container(Role::Code, "c-li", vec![NodeId(41)])),
        (NodeId(41), text_run("qux")),
        (
            NodeId(42),
            container(Role::Cell, "cell-code", vec![NodeId(43), NodeId(44)]),
        ),
        (NodeId(43), text_run("Set ")),
        (
            NodeId(44),
            container(Role::Code, "c-cell", vec![NodeId(45)]),
        ),
        (NodeId(45), text_run("ok")),
        (
            NodeId(46),
            container(Role::Link, "doc-lnk", vec![NodeId(47), NodeId(48)]),
        ),
        (NodeId(47), text_run("Open ")),
        (
            NodeId(48),
            container(Role::Code, "c-doc-lnk", vec![NodeId(49)]),
        ),
        (NodeId(49), text_run("api")),
        (
            NodeId(50),
            container(Role::Code, "c-after-lnk", vec![NodeId(51)]),
        ),
        (NodeId(51), text_run("done()")),
    ]);

    let expected = [
        "Use foo here",
        "Use foo here",
        "fn main() {}",
        "let x = 1;",
        "Quote",
        "echo hi",
        "echo bye",
        "a = 1",
        "b = 2",
        "See bar now",
        "Call baz",
        "Run qux",
        "Set ok",
        "Open api",
        "done()",
    ]
    .join("\n");
    assert_eq!(range_text(&doc_range(&ctx, NodeId(1))), expected);
    assert_eq!(range_text(&doc_range(&ctx, NodeId(7))), "Use foo here");
}

#[test]
fn button_wrapped_headings_expose_text_and_match_find_attribute() {
    let rfc = |ctx: &Arc<Context>, tp: &ComPtr<ITextProvider>, id: u64| {
        let el = simple_of(ctx, NodeId(id));
        let mut raw = ptr::null_mut();
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (tp.vtbl().RangeFromChild)(tp.as_raw(), el.as_raw(), &mut raw) }.ok().unwrap();
        // SAFETY: `RangeFromChild` returned an owned `ITextRangeProvider`.
        unsafe { ComPtr::<ITextRangeProvider>::from_raw(raw) }.unwrap()
    };
    let enclosing = |r: &ComPtr<ITextRangeProvider>| {
        let mut raw = ptr::null_mut();
        // SAFETY: in-process COM provider call in unit test.
        unsafe { (r.vtbl().GetEnclosingElement)(r.as_raw(), &mut raw) }.ok().unwrap();
        // SAFETY: `GetEnclosingElement` returned an owned `IRawElementProviderSimple`.
        let el = unsafe { ComPtr::<IRawElementProviderSimple>::from_raw(raw) }.unwrap();
        automation_id(&el)
    };
    let find_style = |r: &ComPtr<ITextRangeProvider>, style: i32, backward: bool| {
        // SAFETY: in-process COM provider call in unit test.
        unsafe {
            test_client::range_find_attribute(
                r,
                UIA_StyleIdAttributeId,
                *Variant::from_i32(style).as_raw(),
                backward,
            )
        }
        .unwrap()
    };
    let labelled = |role: Role, key: &str, label: &str| {
        let mut n = container(role, key, vec![]);
        n.set_label(label);
        n
    };
    let heading = |key: &str, level: usize, child: u64| {
        let mut n = container(Role::Heading, key, vec![NodeId(child)]);
        n.set_level(level);
        n
    };

    // 1. Control-only RootWebArea (empty_runs == true): adjacent accordion-style headings,
    //    standalone button, value-bearing checkbox inside a heading, and heading-label fallback.
    let mut h_fallback = heading("h-fallback", 3, 9);
    h_fallback.set_label("Fallback");
    let ctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (
            NodeId(1),
            container(
                Role::RootWebArea,
                "doc",
                vec![NodeId(2), NodeId(4), NodeId(6), NodeId(7), NodeId(8)],
            ),
        ),
        (NodeId(2), heading("h-gen", 2, 3)),
        (NodeId(3), labelled(Role::Button, "btn-gen", "General")),
        (NodeId(4), heading("h-adv", 2, 5)),
        (NodeId(5), labelled(Role::Button, "btn-adv", "Advanced")),
        (NodeId(6), labelled(Role::Button, "btn-save", "Save")),
        (NodeId(7), heading("h-chk", 1, 10)),
        (NodeId(10), labelled(Role::CheckBox, "chk", "Enabled")),
        (NodeId(8), h_fallback),
        (NodeId(9), container(Role::Button, "btn-icon", vec![])),
    ]);
    let tp = text_provider_of(&ctx, NodeId(1));

    let r_gen = rfc(&ctx, &tp, 2);
    assert_eq!(range_text(&r_gen), "General");
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(test_client::range_get_text(&r_gen, 0).unwrap().to_string_lossy(), "");
        assert_eq!(test_client::range_get_text(&r_gen, 3).unwrap().to_string_lossy(), "Gen");
    }
    assert_eq!(enclosing(&r_gen), "btn-gen");
    assert_eq!(attr_i32(&r_gen, UIA_StyleIdAttributeId), StyleId_Heading3);
    // Collapsed endpoint inside a heading-wrapped button stays empty.
    // SAFETY: in-process COM provider call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &r_gen,
            TextPatternRangeEndpoint_End,
            &r_gen,
            TextPatternRangeEndpoint_Start,
        )
        .unwrap();
    }
    assert_eq!(range_text(&r_gen), "");

    assert_eq!(range_text(&rfc(&ctx, &tp, 8)), "Fallback");
    assert_eq!(range_text(&rfc(&ctx, &tp, 6)), "", "non-heading button stays empty (no U+FFFC)");
    assert_eq!(range_text(&rfc(&ctx, &tp, 7)), "", "value-bearing control stays empty");

    let full = doc_range(&ctx, NodeId(1));
    let first = find_style(&full, StyleId_Heading3, false).expect("first H3");
    assert_eq!((range_text(&first).as_str(), enclosing(&first).as_str()), ("General", "btn-gen"));
    // SAFETY: in-process COM provider call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &full,
            TextPatternRangeEndpoint_Start,
            &first,
            TextPatternRangeEndpoint_End,
        )
        .unwrap();
    }
    let second = find_style(&full, StyleId_Heading3, false).expect("second H3");
    assert_eq!((range_text(&second).as_str(), enclosing(&second).as_str()), ("Advanced", "btn-adv"));
    // SAFETY: in-process COM provider call in unit test.
    unsafe {
        test_client::range_move_endpoint_by_range(
            &full,
            TextPatternRangeEndpoint_Start,
            &second,
            TextPatternRangeEndpoint_End,
        )
        .unwrap();
    }
    assert!(find_style(&full, StyleId_Heading3, false).is_none());
    let last = find_style(&doc_range(&ctx, NodeId(1)), StyleId_Heading3, true).expect("last H3");
    assert_eq!(range_text(&last), "Advanced");

    // 2. Interior button-wrapped heading between text runs (DocumentRange is State::Runs).
    let ictx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)])),
        (NodeId(2), container(Role::Paragraph, "p1", vec![NodeId(3)])),
        (NodeId(3), text_run("Intro")),
        (NodeId(4), heading("h-mid", 2, 5)),
        (NodeId(5), labelled(Role::Button, "btn-mid", "Details")),
        (NodeId(6), container(Role::Paragraph, "p2", vec![NodeId(7)])),
        (NodeId(7), text_run("Outro")),
    ]);
    let ifull = doc_range(&ictx, NodeId(1));
    assert_eq!(range_text(&find_style(&ifull, StyleId_Heading3, false).unwrap()), "Details");
    assert_eq!(range_text(&find_style(&ifull, StyleId_Heading3, true).unwrap()), "Details");
    assert_eq!(range_text(&find_style(&ifull, StyleId_Normal, false).unwrap()), "Intro");
    assert_eq!(range_text(&find_style(&ifull, StyleId_Normal, true).unwrap()), "Outro");

    // 3. Mixed document with leading button-wrapped heading and trailing text-run heading.
    let mctx = make_context(vec![
        (NodeId(0), container(Role::Window, "win", vec![NodeId(1)])),
        (NodeId(1), container(Role::Document, "doc", vec![NodeId(2), NodeId(4), NodeId(6)])),
        (NodeId(2), heading("h-first", 2, 3)),
        (NodeId(3), labelled(Role::Button, "btn-first", "First")),
        (NodeId(4), container(Role::Paragraph, "body", vec![NodeId(5)])),
        (NodeId(5), text_run("Body")),
        (NodeId(6), heading("h-second", 2, 7)),
        (NodeId(7), text_run("Second")),
    ]);
    let mfull = doc_range(&mctx, NodeId(1));
    assert_eq!(range_text(&find_style(&mfull, StyleId_Heading3, false).unwrap()), "First");
    assert_eq!(range_text(&find_style(&mfull, StyleId_Heading3, true).unwrap()), "Second");
}
