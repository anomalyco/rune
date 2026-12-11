//! Deterministic tests for long editable field accessibility selection across the `RUN_MAX_BYTES`
//! threshold: field-level UTF-8 byte endpoints on Windows, macOS, and Linux AT-SPI, forward and
//! backward direction preservation, multi-byte UTF-8 (accented Latin, CJK, 4-byte emoji), display
//! transform (`El::conceal` / `display_str`) offsets, `Action::SetTextSelection` round-trips,
//! short <-> long threshold transitions, secure-field redaction, and vendored
//! `accesskit_atspi_common` patch parity (`#4686`).

use accesskit::{Action as Ak, Role};
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use accesskit::{ActionData, ActionRequest, TextPosition, TextSelection, TreeId};

use super::RUN_MAX_BYTES;
use super::super::tests_support::ak_node;
use super::super::tree::{LINE_CLASS, LINES_BOX_CLASS};
use crate::{Cx, El, Env, Runtime, TextEdit, col, text_input};

const ATSPI_LIB_RS: &str = include_str!("../../../../../vendor/accesskit_atspi_common/src/lib.rs");
const ATSPI_LONG_TEXT_RS: &str =
    include_str!("../../../../../vendor/accesskit_atspi_common/src/long_text.rs");
const ATSPI_NODE_RS: &str = include_str!("../../../../../vendor/accesskit_atspi_common/src/node.rs");
const ATSPI_ADAPTER_RS: &str =
    include_str!("../../../../../vendor/accesskit_atspi_common/src/adapter.rs");
const ATSPI_PATCH: &str = include_str!("../../../../../vendor/accesskit_atspi_common.patch");

struct Field {
    edit: TextEdit,
    conceal: Vec<std::ops::Range<usize>>,
}

fn field_view(s: &Field, _: &mut Cx<Field>) -> El {
    let mut input = text_input(&s.edit, crate::tok::type_::BODY)
        .key("note")
        .label("Note")
        .w(300.0)
        .on_edit(|s: &mut Field| &mut s.edit);
    if !s.conceal.is_empty() {
        input = input.conceal(s.conceal.clone());
    }
    col().child(input)
}

fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing runtime node keyed {key:?}"))
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[test]
fn long_field_publishes_selection_direction_and_non_ascii_offsets() {
    let prefix = "héllo 🦀 世界\n".repeat(4_000);
    assert!(prefix.len() > RUN_MAX_BYTES);
    let target = "café 🦀 world";
    let full = format!("{prefix}{target}");
    let sel_start = prefix.len() + "caf".len();
    let sel_end = sel_start + "é 🦀".len();

    let mut edit = TextEdit::new(full.clone());
    edit.focused = true;
    edit.set_selection(sel_start, sel_end);
    let mut rt = Runtime::new(
        Field { edit, conceal: Vec::new() },
        field_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let i = node_index_by_key(&rt, "note");
    assert!(rt.core().a11y_uses_long_field(i));
    let tree = rt.accessibility_tree();
    assert!(!tree.nodes.iter().any(|(_, n)| n.role() == Role::TextRun));
    assert!(tree.nodes.iter().any(|(_, n)| n.class_name() == Some(LINES_BOX_CLASS)));

    let (note_id, note) = ak_node(&tree, "note");
    assert_eq!(note.value(), Some(full.as_str()));
    assert_eq!(
        note.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: note_id, character_index: sel_start },
            focus: TextPosition { node: note_id, character_index: sel_end },
        }),
    );

    // Backward selection (anchor > focus) preserves direction on the field node.
    rt.update(|s, _| s.edit.set_selection(sel_end, sel_start));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (note_id, note) = ak_node(&tree, "note");
    assert_eq!(
        note.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: note_id, character_index: sel_end },
            focus: TextPosition { node: note_id, character_index: sel_start },
        }),
    );

    // Collapsed caret after a 4-byte emoji publishes equal anchor and focus byte offsets.
    rt.update(|s, _| s.edit.set_selection(sel_end, sel_end));
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let (note_id, note) = ak_node(&tree, "note");
    assert_eq!(
        note.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: note_id, character_index: sel_end },
            focus: TextPosition { node: note_id, character_index: sel_end },
        }),
    );

    // SetTextSelection round-trips backward non-ASCII byte offsets and clamps mid-char indices.
    let mid_crab = sel_start + "é ".len() + 2;
    let req = ActionRequest {
        action: Ak::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: note_id,
        data: Some(ActionData::SetTextSelection(TextSelection {
            anchor: TextPosition { node: note_id, character_index: sel_end },
            focus: TextPosition { node: note_id, character_index: mid_crab },
        })),
    };
    assert!(rt.a11y_action(&req));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.anchor, sel_end);
    assert_eq!(rt.state.edit.focus, sel_start + "é ".len());
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[test]
fn long_field_selection_transitions_cleanly_across_run_threshold() {
    let head = "café 🦀 ";
    let mut edit = TextEdit::new(head);
    edit.focused = true;
    // Backward selection over "é 🦀" (bytes 3..10, chars 3..6).
    let a = "caf".len();
    let b = a + "é 🦀".len();
    edit.set_selection(b, a);
    let mut rt = Runtime::new(
        Field { edit, conceal: Vec::new() },
        field_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.core().a11y_uses_long_field(node_index_by_key(&rt, "note")));
    let tree = rt.accessibility_tree();
    let (_, note) = ak_node(&tree, "note");
    let short_sel = note.text_selection().copied().expect("short field selection");
    let role_of = |t: &accesskit::TreeUpdate, id| {
        t.nodes.iter().find(|(nid, _)| *nid == id).map(|(_, n)| n.role())
    };
    assert_eq!(
        (role_of(&tree, short_sel.anchor.node), role_of(&tree, short_sel.focus.node)),
        (Some(Role::TextRun), Some(Role::TextRun)),
    );
    assert_eq!((short_sel.anchor.character_index, short_sel.focus.character_index), (6, 3));

    // Grow past RUN_MAX_BYTES while keeping the same backward selection.
    let big = format!("{head}{}", "word ".repeat(14_000));
    assert!(big.len() > RUN_MAX_BYTES);
    rt.update(|s, _| {
        s.edit = TextEdit::new(big.clone());
        s.edit.focused = true;
        s.edit.set_selection(b, a);
    });
    rt.frame(0.0);
    assert!(rt.core().a11y_uses_long_field(node_index_by_key(&rt, "note")));
    let tree = rt.accessibility_tree();
    let (note_id, note) = ak_node(&tree, "note");
    assert_eq!(
        note.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: note_id, character_index: b },
            focus: TextPosition { node: note_id, character_index: a },
        }),
    );

    // Shrink back below RUN_MAX_BYTES: selection returns to TextRun endpoints cleanly.
    rt.update(|s, _| {
        s.edit = TextEdit::new(head);
        s.edit.focused = true;
        s.edit.set_selection(b, a);
    });
    rt.frame(0.0);
    assert!(!rt.core().a11y_uses_long_field(node_index_by_key(&rt, "note")));
    let tree = rt.accessibility_tree();
    let (_, note) = ak_node(&tree, "note");
    let back_sel = note.text_selection().copied().expect("short field selection after shrink");
    assert_eq!(
        (role_of(&tree, back_sel.anchor.node), role_of(&tree, back_sel.focus.node)),
        (Some(Role::TextRun), Some(Role::TextRun)),
    );
    assert_eq!((back_sel.anchor.character_index, back_sel.focus.character_index), (6, 3));
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[test]
fn long_field_selection_uses_display_plain_offsets_with_conceal() {
    let raw = format!("**café** {}", "word ".repeat(14_000));
    assert!(raw.len() > RUN_MAX_BYTES);
    let mut edit = TextEdit::new(raw);
    edit.focused = true;
    // Conceal the leading "**" (0..2) and trailing "**" (7..9) around "café" (2..7).
    let conceal = vec![0..2, 7..9];
    edit.set_concealed(conceal.clone());
    // Model bytes 2..7 ("café") map to display bytes 0..5.
    edit.set_selection(2, 7);
    let mut rt = Runtime::new(
        Field { edit, conceal },
        field_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().a11y_uses_long_field(node_index_by_key(&rt, "note")));
    let tree = rt.accessibility_tree();
    let (note_id, note) = ak_node(&tree, "note");
    assert!(note.value().is_some_and(|v| v.starts_with("café ")));
    assert_eq!(
        note.text_selection(),
        Some(&TextSelection {
            anchor: TextPosition { node: note_id, character_index: 0 },
            focus: TextPosition { node: note_id, character_index: "café".len() },
        }),
    );
}

#[test]
fn long_secure_field_omits_value_lines_and_selection() {
    let secret = "s3cr3t!".repeat(10_000);
    assert!(secret.len() > RUN_MAX_BYTES);
    let mut edit = TextEdit::new(secret).secure();
    edit.focused = true;
    edit.set_selection(5, 25);
    let mut rt = Runtime::new(
        Field { edit, conceal: Vec::new() },
        field_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.core().a11y_uses_long_field(node_index_by_key(&rt, "note")));
    let tree = rt.accessibility_tree();
    let (_, note) = ak_node(&tree, "note");
    assert_eq!(note.role(), Role::PasswordInput);
    assert!(note.value().is_none());
    assert!(note.text_selection().is_none());
    assert!(!note.supports_action(Ak::SetTextSelection));
    for (_, n) in &tree.nodes {
        assert_ne!(n.role(), Role::TextRun);
        assert!(!matches!(n.class_name(), Some(LINES_BOX_CLASS | LINE_CLASS)));
        if let Some(v) = n.value() {
            assert!(!v.contains("s3cr3t!"));
        }
    }
}

#[test]
fn atspi_vendor_carries_long_text_support_and_matches_patch() {
    assert!(ATSPI_LIB_RS.contains("mod long_text;"));
    assert!(ATSPI_LONG_TEXT_RS.contains("pub(crate) fn long_text"));
    assert!(ATSPI_LONG_TEXT_RS.contains("node.is_password_input()"));
    assert!(ATSPI_LONG_TEXT_RS.contains("pub(crate) fn usv_at_byte"));
    assert!(ATSPI_LONG_TEXT_RS.contains("pub(crate) fn byte_at_usv"));
    assert!(ATSPI_NODE_RS.contains("self.0.supports_text_ranges() || long_text(self.0).is_some()"));
    assert!(ATSPI_NODE_RS.contains("self.0.is_text_input() && self.supports_text()"));
    assert!(ATSPI_ADAPTER_RS.contains("fn node_selection_state("));
    assert!(ATSPI_ADAPTER_RS.contains("fn node_text<'a>("));
    assert!(ATSPI_PATCH.contains("diff --git a/src/long_text.rs b/src/long_text.rs"));
    assert!(ATSPI_PATCH.contains("diff --git a/src/adapter.rs b/src/adapter.rs"));
    assert!(ATSPI_PATCH.contains("diff --git a/src/lib.rs b/src/lib.rs"));
    assert!(ATSPI_PATCH.contains("+mod long_text;"));
    assert!(ATSPI_PATCH.contains("+        self.0.supports_text_ranges() || long_text(self.0).is_some()"));
    assert!(ATSPI_PATCH.contains("+fn node_selection_state("));
}

#[test]
fn elided_field_over_64kib_still_emits_visible_drawn_and_spelling_runs() {
    let _guard = crate::spell::with_test_misspelled(|text: &str| {
        let mut out = Vec::new();
        for needle in ["wrnog", "anotherr"] {
            let mut at = 0;
            while let Some(pos) = text[at..].find(needle) {
                let start = at + pos;
                let end = start + needle.len();
                out.push((start, end));
                at = end;
            }
        }
        out.sort_unstable();
        out
    });

    struct ClampedLong {
        edit: TextEdit,
    }
    fn view(s: &ClampedLong, _: &mut Cx<ClampedLong>) -> El {
        let mut input = text_input(&s.edit, crate::tok::type_::BODY)
            .key("clamped_big")
            .label("Clamped big")
            .w(1600.0)
            .h(120.0)
            .spellcheck(true)
            .on_edit(|s: &mut ClampedLong| &mut s.edit);
        if let Some(t) = &mut input.text {
            t.wrap = true;
            t.max_lines = 420;
        }
        col().size(1640.0, 140.0).child(input)
    }

    let mut body = String::from("Hello wrnog world ");
    body.push_str(&"word ".repeat(26_000));
    body.push_str("anotherr");
    assert!(body.len() > RUN_MAX_BYTES);

    let mut rt = Runtime::new(
        ClampedLong { edit: TextEdit::new(body) },
        view,
        (1640.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);

    let idx = node_index_by_key(&rt, "clamped_big");
    let el = rt.tree.nodes[idx].elided.expect("clamped 130 KiB single-paragraph field must elide");
    let full_len = rt.state.edit.text.len();
    assert!(
        el.drawn_len(full_len) > RUN_MAX_BYTES,
        "clamped elided output ({} B) must exceed 64 KiB threshold",
        el.drawn_len(full_len),
    );
    assert!(rt.core().a11y_uses_long_field(idx));

    let tree = rt.accessibility_tree();
    let (_, node) = ak_node(&tree, "clamped_big");
    let val = node.value().expect("clamped long field value");
    let box_node = node
        .children()
        .iter()
        .find_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINES_BOX_CLASS))
        .expect("missing \x1frune-lines container");
    let lines: Vec<&accesskit::Node> = box_node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINE_CLASS))
        .collect();
    assert!(!lines.is_empty(), "elided output > 64 KiB must still emit visible drawn runs");
    let err_words: Vec<&str> = lines
        .iter()
        .filter(|n| n.is_spelling_error())
        .map(|n| {
            let (a, b) = n.author_id().and_then(|s| s.split_once(':')).expect("line span");
            &val[a.parse::<usize>().unwrap()..b.parse::<usize>().unwrap()]
        })
        .collect();
    assert_eq!(err_words, vec!["wrnog"]);
}

#[test]
fn long_field_spelling_splits_past_512_runs_without_dropping_marks() {
    let _guard = crate::spell::with_test_misspelled(|text: &str| {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(pos) = text[at..].find("wrnog") {
            let start = at + pos;
            let end = start + "wrnog".len();
            out.push((start, end));
            at = end;
        }
        out
    });

    struct ManyMixed {
        edit: TextEdit,
    }
    fn view(s: &ManyMixed, _: &mut Cx<ManyMixed>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(440.0, 5100.0).child(
            text_input(&s.edit, style)
                .key("many_mixed")
                .label("Many mixed")
                .w(400.0)
                .h(5000.0)
                .spellcheck(true)
                .on_edit(|s: &mut ManyMixed| &mut s.edit),
        )
    }

    let mixed_lines = 220usize;
    let mut body = "ok wrnog ok\n".repeat(mixed_lines);
    body.push_str(&"clean filler line of text\n".repeat(2600));
    assert!(body.len() > RUN_MAX_BYTES);

    let mut rt = Runtime::new(
        ManyMixed { edit: TextEdit::new(body) },
        view,
        (440.0, 5100.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    rt.frame(0.0);

    let idx = node_index_by_key(&rt, "many_mixed");
    assert!(rt.core().a11y_uses_long_field(idx));
    let tree = rt.accessibility_tree();
    let (_, node) = ak_node(&tree, "many_mixed");
    let val = node.value().expect("long field value");
    let box_node = node
        .children()
        .iter()
        .find_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINES_BOX_CLASS))
        .expect("missing \x1frune-lines container");
    let lines: Vec<&accesskit::Node> = box_node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some(LINE_CLASS))
        .collect();
    assert!(
        lines.len() > 512,
        "220 mixed lines must emit > 512 split runs (got {})",
        lines.len(),
    );
    let err_words: Vec<&str> = lines
        .iter()
        .filter(|n| n.is_spelling_error())
        .map(|n| {
            let (a, b) = n.author_id().and_then(|s| s.split_once(':')).expect("line span");
            &val[a.parse::<usize>().unwrap()..b.parse::<usize>().unwrap()]
        })
        .collect();
    assert_eq!(err_words.len(), mixed_lines);
    assert!(err_words.iter().all(|&w| w == "wrnog"));
}

#[test]
fn split_lines_for_spelling_preserves_leading_errors_under_tight_budget() {
    let text = "a bad b bad c bad d";
    let n = text.len();
    let line = super::runs::Line {
        range: 0..n,
        text: None,
        raw_offsets: None,
        rect: [0.0, 0.0, n as f32 * 8.0, 16.0],
        lengths: vec![1; n],
        positions: (0..n).map(|k| k as f32 * 8.0).collect(),
        widths: vec![8.0; n],
        word_starts: Vec::new(),
        rtl: false,
        continues_line: false,
        spelling_error: false,
    };
    let misspelled = [(2, 5), (8, 11), (14, 17)];
    let split = super::spelling::split_lines_for_spelling_with(
        Some(text),
        vec![line],
        &misspelled,
        4,
        true,
    );
    assert!(split.len() <= 4);
    assert_eq!(split.first().unwrap().range.start, 0);
    assert_eq!(split.last().unwrap().range.end, n);
    assert!(split.windows(2).all(|w| w[0].range.end == w[1].range.start && w[1].continues_line));
    let errs: Vec<&str> = split
        .iter()
        .filter(|l| l.spelling_error)
        .map(|l| &text[l.range.clone()])
        .collect();
    assert_eq!(errs, vec!["bad"]);
}
