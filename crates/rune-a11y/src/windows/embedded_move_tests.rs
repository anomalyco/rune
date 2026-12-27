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
    if t.is_empty() && cmp(r, TextPatternRangeEndpoint_Start, r, TextPatternRangeEndpoint_End) != 0 {
        format!("emb:{}", enclosing_aid(r))
    } else {
        format!("txt:{t}")
    }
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

fn seg_run(s: &str, starts_word_at_zero: bool) -> Node {
    let lens: Vec<u8> = s.chars().map(|c| c.len_utf8() as u8).collect();
    let vis = s.strip_suffix("\r\n").or_else(|| s.strip_suffix('\n')).unwrap_or(s);
    let vis_len = lens.len() - usize::from(vis.len() != s.len());
    let mut ws = rune_text_types::segmenter::word_starts_for_lengths(vis, &lens[..vis_len]);
    if starts_word_at_zero
        && rune_text_types::segmenter::first_segment_is_word(vis)
        && ws.first() != Some(&0)
    {
        ws.insert(0, 0);
    }
    let mut n = Node::new(Role::TextRun);
    n.set_value(s);
    n.set_character_lengths(lens);
    n.set_word_starts(ws);
    n
}

fn move_unit(r: &ComPtr<ITextRangeProvider>, unit: TextUnit, count: i32) -> i32 {
    let mut moved = 0i32;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().Move)(r.as_raw(), unit, count, &mut moved) }.ok().unwrap();
    moved
}

fn move_ep_unit(
    r: &ComPtr<ITextRangeProvider>,
    ep: TextPatternRangeEndpoint,
    unit: TextUnit,
    count: i32,
) -> i32 {
    let mut moved = 0i32;
    // SAFETY: in-process COM call in unit test.
    unsafe { (r.vtbl().MoveEndpointByUnit)(r.as_raw(), ep, unit, count, &mut moved) }.ok().unwrap();
    moved
}

fn expand_word(r: &ComPtr<ITextRangeProvider>) {
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_expand_to_enclosing_unit(r, TextUnit_Word) }.unwrap();
}

fn set_ep(
    r: &ComPtr<ITextRangeProvider>,
    ep: TextPatternRangeEndpoint,
    other: &ComPtr<ITextRangeProvider>,
    other_ep: TextPatternRangeEndpoint,
) {
    // SAFETY: in-process COM call in unit test.
    unsafe { test_client::range_move_endpoint_by_range(r, ep, other, other_ep) }.unwrap();
}

fn tail_text(caret: &ComPtr<ITextRangeProvider>, doc: &ComPtr<ITextRangeProvider>) -> String {
    let span = clone_r(caret);
    set_ep(&span, TextPatternRangeEndpoint_End, doc, TextPatternRangeEndpoint_End);
    text_of(&span)
}

fn word_tails(
    role: Role,
    runs: &[(&str, bool, bool)],
) -> (Vec<String>, Vec<String>, ComPtr<ITextRangeProvider>, Arc<Context>) {
    let mut nodes = vec![(NodeId(0), box_n(Role::Window, "win", vec![NodeId(1)]))];
    let ids: Vec<NodeId> = (0..runs.len()).map(|i| NodeId(2 + i as u64)).collect();
    nodes.push((NodeId(1), box_n(role, "root", ids.clone())));
    for (i, &(s, zero, link_prev)) in runs.iter().enumerate() {
        let mut n = seg_run(s, zero);
        if link_prev && i > 0 {
            n.set_previous_on_line(ids[i - 1]);
            nodes[1 + i].1.set_next_on_line(ids[i]);
        }
        nodes.push((ids[i], n));
    }
    let ctx = make_ctx(nodes);
    let tp = tp_of(&ctx, 1);
    // SAFETY: in-process COM call in unit test.
    let doc = unsafe { test_client::document_range(&tp) }.unwrap();
    let caret = clone_r(&doc);
    set_ep(&caret, TextPatternRangeEndpoint_End, &doc, TextPatternRangeEndpoint_Start);

    let mut fwd = vec![tail_text(&caret, &doc)];
    for _ in 0..64 {
        let m = move_unit(&caret, TextUnit_Word, 1);
        if m == 0 {
            break;
        }
        assert_eq!(m, 1);
        fwd.push(tail_text(&caret, &doc));
    }
    assert_eq!(move_unit(&caret, TextUnit_Word, 1), 0);

    let mut bwd = Vec::new();
    for _ in 0..64 {
        let m = move_unit(&caret, TextUnit_Word, -1);
        if m == 0 {
            break;
        }
        assert_eq!(m, -1);
        bwd.push(tail_text(&caret, &doc));
    }
    assert_eq!(move_unit(&caret, TextUnit_Word, -1), 0);
    (fwd, bwd, doc, ctx)
}

#[test]
fn uia_word_navigation_skips_whitespace_with_real_word_starts() {
    let cases: &[(&str, &[&str])] = &[
        ("ab cd", &["ab cd", "cd", ""]),
        ("ab   cd", &["ab   cd", "cd", ""]),
        ("  ab  ", &["  ab  ", "ab  ", ""]),
        ("ab\tcd", &["ab\tcd", "cd", ""]),
        ("ab\u{00A0}cd", &["ab\u{00A0}cd", "cd", ""]),
        ("Привет, мир", &["Привет, мир", "мир", ""]),
        ("hello, world!", &["hello, world!", "world!", ""]),
        ("a; b: c? d!", &["a; b: c? d!", "b: c? d!", "c? d!", "d!", ""]),
        ("a - b – c — d", &["a - b – c — d", "b – c — d", "c — d", "d", ""]),
        ("foo.bar", &["foo.bar", ""]),
        ("1,000.50", &["1,000.50", ""]),
        ("3.14", &["3.14", ""]),
        ("can't", &["can't", ""]),
        ("l'homme", &["l'homme", ""]),
        ("well-known", &["well-known", "known", ""]),
        ("src/main.rs", &["src/main.rs", "main.rs", ""]),
        ("a(b)", &["a(b)", "b)", ""]),
        ("(a) [b] {c}", &["(a) [b] {c}", "a) [b] {c}", "b] {c}", "c}", ""]),
        ("\"hi\" 'yo' …", &["\"hi\" 'yo' …", "hi\" 'yo' …", "yo' …", ""]),
        ("a/b\\c|d", &["a/b\\c|d", "b\\c|d", "c|d", "d", ""]),
        ("hi 👋 bye", &["hi 👋 bye", "👋 bye", "bye", ""]),
        ("a 🇺🇸 b", &["a 🇺🇸 b", "🇺🇸 b", "b", ""]),
        ("a 👨‍👩‍👧 b", &["a 👨‍👩‍👧 b", "👨‍👩‍👧 b", "b", ""]),
        ("a #\u{FE0F}\u{20E3} b", &["a #\u{FE0F}\u{20E3} b", "#\u{FE0F}\u{20E3} b", "b", ""]),
        ("a *\u{FE0F}\u{20E3} b", &["a *\u{FE0F}\u{20E3} b", "*\u{FE0F}\u{20E3} b", "b", ""]),
        ("a Ⓐ ㋐ 🏽 b", &["a Ⓐ ㋐ 🏽 b", "Ⓐ ㋐ 🏽 b", "㋐ 🏽 b", "🏽 b", "b", ""]),
        ("你好世界", &["你好世界", "好世界", "世界", "界", ""]),
        ("你好，世界。", &["你好，世界。", "好，世界。", "世界。", "界。", ""]),
        ("「東京」、大阪！？『日本』", &["「東京」、大阪！？『日本』", "東京」、大阪！？『日本』", "京」、大阪！？『日本』", "大阪！？『日本』", "阪！？『日本』", "日本』", "本』", ""]),
        ("カタカナ、テスト", &["カタカナ、テスト", "テスト", ""]),
        ("مرحبا، عالم؛ كيف؟", &["مرحبا، عالم؛ كيف؟", "عالم؛ كيف؟", "كيف؟", ""]),
        ("cafe\u{0301}, resume\u{0301}!", &["cafe\u{0301}, resume\u{0301}!", "resume\u{0301}!", ""]),
        ("Hello, мир! 你好 123", &["Hello, мир! 你好 123", "мир! 你好 123", "你好 123", "好 123", "123", ""]),
        ("привет мир", &["привет мир", "мир", ""]),
        ("---", &["---", ""]),
        ("   ", &["   ", ""]),
        ("\n", &["\n", ""]),
    ];
    for &(input, want_fwd) in cases {
        let (fwd, bwd, _, _ctx) = word_tails(Role::MultilineTextInput, &[(input, false, false)]);
        let want: Vec<String> = want_fwd.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(fwd, want, "forward word stops for {input:?}");
        let mut want_bwd = want[..want.len() - 1].to_vec();
        want_bwd.reverse();
        assert_eq!(bwd, want_bwd, "backward word stops for {input:?}");
    }

    // Cross-run same-line splits around spaces.
    for runs in [
        &[("ab ", false, false), ("cd", true, true)][..],
        &[("ab", false, false), (" cd", false, true)][..],
        &[("ab", false, false), (" ", false, true), ("cd", true, true)][..],
    ] {
        let (fwd, bwd, _, _ctx) = word_tails(Role::MultilineTextInput, runs);
        assert_eq!(fwd, ["ab cd", "cd", ""], "cross-run forward {runs:?}");
        assert_eq!(bwd, ["cd", "ab cd"], "cross-run backward {runs:?}");
    }

    // Indented and blank paragraphs in a Document (matching shaped/waiting producer conventions).
    let doc_runs = [("ab\n", false, false), ("    cd\n", false, false), ("\n", false, false), ("ef", false, false)];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &doc_runs);
    assert_eq!(fwd, ["ab\n    cd\n\nef", "cd\n\nef", "ef", ""]);
    assert_eq!(bwd, ["ef", "cd\n\nef", "ab\n    cd\n\nef"]);

    // First-segment paragraph-start classification matches is_word_segment:
    // U+202F joins "ls" into one UAX #29 segment (must be visited, not skipped), while U+2066
    // (Word_Break=Format) + space is non-word (must be skipped in both directions).
    let nnbsp_runs = [("ab\n", false, false), ("\u{202F}ls", false, false)];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &nnbsp_runs);
    assert_eq!(fwd, ["ab\n\u{202F}ls", "\u{202F}ls", ""]);
    assert_eq!(bwd, ["\u{202F}ls", "ab\n\u{202F}ls"]);

    let lri_space_runs = [("ab\n", false, false), ("\u{2066} cd", false, false)];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &lri_space_runs);
    assert_eq!(fwd, ["ab\n\u{2066} cd", "cd", ""]);
    assert_eq!(bwd, ["cd", "ab\n\u{2066} cd"]);

    let lri_word_runs = [("ab\n", false, false), ("\u{2066}cd", false, false)];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &lri_word_runs);
    assert_eq!(fwd, ["ab\n\u{2066}cd", "cd", ""]);
    assert_eq!(bwd, ["cd", "ab\n\u{2066}cd"]);

    let lri_blank_runs = [("ab\n", false, false), ("\u{2066} \n", false, false), ("ef", false, false)];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &lri_blank_runs);
    assert_eq!(fwd, ["ab\n\u{2066} \nef", "ef", ""]);
    assert_eq!(bwd, ["ef", "ab\n\u{2066} \nef"]);

    // Paragraphs starting with punctuation (ASCII or Unicode) and punctuation-only paragraphs are skipped.
    let punct_doc_runs = [
        ("ab\n", false, false),
        ("(hello)\n", false, false),
        ("---\n", false, false),
        (", мир\n", false, false),
        ("\"quoted\"", false, false),
    ];
    let (fwd, bwd, _, _ctx) = word_tails(Role::Document, &punct_doc_runs);
    assert_eq!(
        fwd,
        [
            "ab\n(hello)\n---\n, мир\n\"quoted\"",
            "hello)\n---\n, мир\n\"quoted\"",
            "мир\n\"quoted\"",
            "quoted\"",
            "",
        ]
    );
    assert_eq!(
        bwd,
        [
            "quoted\"",
            "мир\n\"quoted\"",
            "hello)\n---\n, мир\n\"quoted\"",
            "ab\n(hello)\n---\n, мир\n\"quoted\"",
        ]
    );

    // Expanding words in "Привет, мир" groups the comma with "Привет" rather than announcing "," alone.
    let (_, _, ru_doc, _ctx) = word_tails(Role::MultilineTextInput, &[("Привет, мир", false, false)]);
    let ru = clone_r(&ru_doc);
    set_ep(&ru, TextPatternRangeEndpoint_End, &ru_doc, TextPatternRangeEndpoint_Start);
    expand_word(&ru);
    assert_eq!(text_of(&ru), "Привет, ");
    assert_eq!(move_unit(&ru, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ru), "мир");
    assert_eq!(move_unit(&ru, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&ru), "Привет, ");

    // ExpandToEnclosingUnit includes trailing space (matching Notepad / long_text), both at start
    // and when starting on the space itself, and Move on a non-degenerate range steps by words.
    let (_, _, doc, _ctx) = word_tails(Role::MultilineTextInput, &[("ab   cd", false, false)]);
    let r = clone_r(&doc);
    set_ep(&r, TextPatternRangeEndpoint_End, &doc, TextPatternRangeEndpoint_Start);
    expand_word(&r);
    assert_eq!(text_of(&r), "ab   ");
    assert_eq!(move_unit(&r, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&r), "cd");
    assert_eq!(move_unit(&r, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&r), "ab   ");

    let on_space = clone_r(&doc);
    set_ep(&on_space, TextPatternRangeEndpoint_End, &doc, TextPatternRangeEndpoint_Start);
    assert_eq!(move_unit(&on_space, TextUnit_Character, 2), 2);
    expand_word(&on_space);
    assert_eq!(text_of(&on_space), "ab   ");

    // MoveEndpointByUnit skips intermediate spaces for both End and Start.
    let ep = clone_r(&doc);
    set_ep(&ep, TextPatternRangeEndpoint_End, &doc, TextPatternRangeEndpoint_Start);
    assert_eq!(move_ep_unit(&ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ep), "ab   ");
    assert_eq!(move_ep_unit(&ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ep), "ab   cd");
    assert_eq!(move_ep_unit(&ep, TextPatternRangeEndpoint_Start, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ep), "cd");
    assert_eq!(move_ep_unit(&ep, TextPatternRangeEndpoint_Start, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&ep), "ab   cd");

    // MoveEndpointByUnit skips punctuation in both directions for both End and Start.
    let ru_ep = clone_r(&ru_doc);
    set_ep(&ru_ep, TextPatternRangeEndpoint_End, &ru_doc, TextPatternRangeEndpoint_Start);
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ru_ep), "Привет, ");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ru_ep), "Привет, мир");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_End, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&ru_ep), "Привет, ");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_End, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&ru_ep), "");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 2), 2);
    assert_eq!(text_of(&ru_ep), "Привет, мир");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&ru_ep), "мир");
    assert_eq!(move_ep_unit(&ru_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&ru_ep), "Привет, мир");

    // MoveEndpointByUnit visits keycap emoji sequences as word stops in both directions while
    // skipping adjacent punctuation.
    let (_, _, kc_doc, _kc_ctx) = word_tails(
        Role::MultilineTextInput,
        &[("a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b", false, false)],
    );
    let kc_ep = clone_r(&kc_doc);
    set_ep(&kc_ep, TextPatternRangeEndpoint_End, &kc_doc, TextPatternRangeEndpoint_Start);
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "a, ");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} ");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} ");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} ");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} ");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_End, TextUnit_Word, 2), 2);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "#\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "*\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, 1), 1);
    assert_eq!(text_of(&kc_ep), "b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&kc_ep), "*\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&kc_ep), "#\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b");
    assert_eq!(move_ep_unit(&kc_ep, TextPatternRangeEndpoint_Start, TextUnit_Word, -1), -1);
    assert_eq!(text_of(&kc_ep), "a, #\u{FE0F}\u{20E3} *\u{FE0F}\u{20E3} b");
}
