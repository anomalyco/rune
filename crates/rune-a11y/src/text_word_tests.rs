//! Table-driven cross-platform `TextPosition` word navigation tests backed by real
//! `word_starts_for_lengths` and `first_segment_is_word` output.

use crate::{A11yTree, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

fn seg_run(s: &str, starts_word_at_zero: bool) -> Node {
    let lens: Vec<u8> = s.chars().map(|c| c.len_utf8() as u8).collect();
    let vis = s.strip_suffix('\n').unwrap_or(s);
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

fn build_tree(role: Role, runs: &[(&str, bool, bool)]) -> A11yTree {
    let ids: Vec<NodeId> = (0..runs.len()).map(|i| NodeId(2 + i as u64)).collect();
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut container = Node::new(role);
    container.set_children(ids.clone());
    let mut nodes = vec![(NodeId(0), root), (NodeId(1), container)];
    for (i, &(s, zero, link_prev)) in runs.iter().enumerate() {
        let mut n = seg_run(s, zero);
        if link_prev && i > 0 {
            n.set_previous_on_line(ids[i - 1]);
            nodes[1 + i].1.set_next_on_line(ids[i]);
        }
        nodes.push((ids[i], n));
    }
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    )
}

fn tail_text(pos: super::TextPosition<'_>) -> String {
    let mut r = pos.to_degenerate_range();
    r.set_end(pos.document_end());
    r.text()
}

fn word_tails(role: Role, runs: &[(&str, bool, bool)]) -> (Vec<String>, Vec<String>) {
    let tree = build_tree(role, runs);
    let root = tree.node_by_id(NodeId(1)).unwrap();

    let mut pos = root.document_start();
    let mut fwd = vec![tail_text(pos)];
    for _ in 0..64 {
        if pos.is_document_end() {
            break;
        }
        let next = pos.forward_to_word_start();
        assert_ne!(next, pos, "forward_to_word_start stalled on {runs:?}");
        pos = next;
        fwd.push(tail_text(pos));
    }
    assert!(pos.is_document_end());

    let mut bwd = Vec::new();
    for _ in 0..64 {
        if pos.is_document_start() {
            break;
        }
        let prev = pos.backward_to_word_start();
        assert_ne!(prev, pos, "backward_to_word_start stalled on {runs:?}");
        pos = prev;
        bwd.push(tail_text(pos));
    }
    assert!(pos.is_document_start());
    (fwd, bwd)
}

#[test]
fn word_navigation_skips_punctuation_and_symbols_in_both_directions() {
    let cases: &[(&str, &[&str])] = &[
        ("Привет, мир", &["Привет, мир", "мир", ""]),
        ("hello, world!", &["hello, world!", "world!", ""]),
        ("a; b: c? d!", &["a; b: c? d!", "b: c? d!", "c? d!", "d!", ""]),
        ("a - b – c — d", &["a - b – c — d", "b – c — d", "c — d", "d", ""]),
        ("a(b)", &["a(b)", "b)", ""]),
        ("(a) [b] {c}", &["(a) [b] {c}", "a) [b] {c}", "b] {c}", "c}", ""]),
        ("\"hi\" 'yo' …", &["\"hi\" 'yo' …", "hi\" 'yo' …", "yo' …", ""]),
        ("a/b\\c|d", &["a/b\\c|d", "b\\c|d", "c|d", "d", ""]),
        ("well-known", &["well-known", "known", ""]),
        ("src/main.rs", &["src/main.rs", "main.rs", ""]),
        ("1,000.50", &["1,000.50", ""]),
        ("3.14", &["3.14", ""]),
        ("can't", &["can't", ""]),
        ("l'homme", &["l'homme", ""]),
        ("foo_bar", &["foo_bar", ""]),
        ("___", &["___", ""]),
        ("---", &["---", ""]),
        ("...", &["...", ""]),
        ("你好，世界。", &["你好，世界。", "好，世界。", "世界。", "界。", ""]),
        ("「東京」、大阪！？『日本』", &["「東京」、大阪！？『日本』", "東京」、大阪！？『日本』", "京」、大阪！？『日本』", "大阪！？『日本』", "阪！？『日本』", "日本』", "本』", ""]),
        ("カタカナ、テスト", &["カタカナ、テスト", "テスト", ""]),
        ("مرحبا، عالم؛ كيف؟", &["مرحبا، عالم؛ كيف؟", "عالم؛ كيف؟", "كيف؟", ""]),
        ("hi 👋 bye", &["hi 👋 bye", "👋 bye", "bye", ""]),
        ("a 🇺🇸 b", &["a 🇺🇸 b", "🇺🇸 b", "b", ""]),
        ("a 👍🏽 b", &["a 👍🏽 b", "👍🏽 b", "b", ""]),
        ("a ❤️ b", &["a ❤️ b", "❤️ b", "b", ""]),
        ("a 👨‍👩‍👧 b", &["a 👨‍👩‍👧 b", "👨‍👩‍👧 b", "b", ""]),
        ("a #\u{FE0F}\u{20E3} b", &["a #\u{FE0F}\u{20E3} b", "#\u{FE0F}\u{20E3} b", "b", ""]),
        ("a *\u{FE0F}\u{20E3} b", &["a *\u{FE0F}\u{20E3} b", "*\u{FE0F}\u{20E3} b", "b", ""]),
        ("a Ⓐ ㋐ 🏽 b", &["a Ⓐ ㋐ 🏽 b", "Ⓐ ㋐ 🏽 b", "㋐ 🏽 b", "🏽 b", "b", ""]),
        ("_foo", &["_foo", ""]),
        ("cafe\u{0301}, resume\u{0301}!", &["cafe\u{0301}, resume\u{0301}!", "resume\u{0301}!", ""]),
        ("a \u{0300}b", &["a \u{0300}b", "b", ""]),
        ("Hello, мир! 你好 123", &["Hello, мир! 你好 123", "мир! 你好 123", "你好 123", "好 123", "123", ""]),
    ];
    for &(input, want_fwd) in cases {
        let (fwd, bwd) = word_tails(Role::MultilineTextInput, &[(input, false, false)]);
        let want: Vec<String> = want_fwd.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(fwd, want, "forward word stops for {input:?}");
        let mut want_bwd = want[..want.len() - 1].to_vec();
        want_bwd.reverse();
        assert_eq!(bwd, want_bwd, "backward word stops for {input:?}");
    }

    // Cross-run same-line splits around punctuation never invent punctuation stops.
    for runs in [
        &[("Привет,", false, false), (" мир", false, true)][..],
        &[("Привет", false, false), (", ", false, true), ("мир", true, true)][..],
        &[("hello", false, false), (", world!", false, true)][..],
    ] {
        let (fwd, bwd) = word_tails(Role::MultilineTextInput, runs);
        let full: String = runs.iter().map(|(s, _, _)| *s).collect();
        let tail = if full.starts_with("hello") { "world!" } else { "мир" };
        assert_eq!(fwd, [full.as_str(), tail, ""], "cross-run forward {runs:?}");
        assert_eq!(bwd, [tail, full.as_str()], "cross-run backward {runs:?}");
    }
}

#[test]
fn paragraph_starting_with_punctuation_is_not_a_word_stop() {
    let doc_runs = [
        ("ab\n", false, false),
        ("(hello)\n", false, false),
        ("---\n", false, false),
        (", мир\n", false, false),
        ("「東京」\n", false, false),
        ("\"quoted\"", false, false),
    ];
    let (fwd, bwd) = word_tails(Role::Document, &doc_runs);
    let want = vec![
        "ab\n(hello)\n---\n, мир\n「東京」\n\"quoted\"",
        "hello)\n---\n, мир\n「東京」\n\"quoted\"",
        "мир\n「東京」\n\"quoted\"",
        "東京」\n\"quoted\"",
        "京」\n\"quoted\"",
        "quoted\"",
        "",
    ];
    assert_eq!(fwd, want, "forward paragraph-start punctuation stops");
    let mut want_bwd = want[..want.len() - 1].to_vec();
    want_bwd.reverse();
    assert_eq!(bwd, want_bwd, "backward paragraph-start punctuation stops");

    // Word expansion attaches trailing punctuation and space to the preceding word.
    let tree = build_tree(Role::MultilineTextInput, &[("Привет, мир", false, false)]);
    let root = tree.node_by_id(NodeId(1)).unwrap();
    let p0 = root.document_start();
    assert!(p0.is_word_start());
    let mut r0 = p0.to_degenerate_range();
    r0.set_end(p0.forward_to_word_end());
    assert_eq!(r0.text(), "Привет, ");
    let p1 = p0.forward_to_word_start();
    assert!(p1.is_word_start());
    let mut r1 = p1.to_degenerate_range();
    r1.set_end(p1.forward_to_word_end());
    assert_eq!(r1.text(), "мир");

    // On a run starting with punctuation, index 0 is not a word start; index 1 ("hello)") is.
    let ptree = build_tree(Role::Document, &[("(hello)", false, false)]);
    let proot = ptree.node_by_id(NodeId(1)).unwrap();
    let lead = proot.document_start();
    assert!(!lead.is_word_start());
    let word = lead.forward_to_word_start();
    assert!(word.is_word_start());
    let mut wr = word.to_degenerate_range();
    wr.set_end(word.forward_to_word_end());
    assert_eq!(wr.text(), "hello)");
}
