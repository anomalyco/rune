//! Unit tests for per-range spellcheck opt-out (`El::spellcheck_skip` / `El::spellcheck_skip_range`
//! and automatic `Mark::Pill` exclusion), AccessKit `is_spelling_error` `TextRun` splitting,
//! `.secure()` redaction, typing-pause coherence, field-menu filtering, and vendored adapter
//! patch parity.

use std::ops::Range;

use rune_a11y::{Node as AkNode, NodeId as AkId, Role};
use serde_json::Value;

use super::runs;
use crate::a11y::dump;
use crate::{Cx, El, Env, Key, KeyEvent, PaintCommand, PopupEntry, Runtime, TextEdit, TextStyle, col, text, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

/// Deterministic checker flagging every occurrence of known test tokens so tests run identically
/// across Linux, macOS, and Windows without system dictionaries or worker threads.
fn fake_checker(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for needle in ["Alicja", "wrnog", "m8i-8xlarge", "mispelled", "anotherr", "secretword"] {
        let mut from = 0;
        while let Some(pos) = s[from..].find(needle) {
            let start = from + pos;
            let end = start + needle.len();
            out.push((start, end));
            from = end;
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn text_runs_for<'a>(
    tree: &'a rune_a11y::TreeUpdate,
    key: &str,
) -> (&'a AkNode, Vec<(AkId, &'a AkNode)>) {
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"));
    let runs = node
        .children()
        .iter()
        .filter_map(|cid| {
            tree.nodes
                .iter()
                .find(|(id, _)| id == cid)
                .map(|(id, n)| (*id, n))
        })
        .filter(|(_, n)| n.role() == Role::TextRun)
        .collect();
    (node, runs)
}

fn find_json<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.get("key").and_then(Value::as_str) == Some(key) {
        return Some(v);
    }
    v.get("children")?
        .as_array()?
        .iter()
        .find_map(|c| find_json(c, key))
}

fn spelling_fill_count(snap: &crate::SnapshotFrame, key: &str) -> usize {
    snap.snapshot
        .commands
        .iter()
        .filter(|c| {
            matches!(
                c,
                PaintCommand::Fill {
                    role: "spelling",
                    key: Some(k),
                    ..
                } if k.as_ref() == key
            )
        })
        .count()
}

fn assert_split_run_invariants<S>(rt: &Runtime<S>, key: &str, expected_value: &str) {
    let tree = rt.accessibility_tree();
    let (node, runs) = text_runs_for(&tree, key);
    assert_eq!(node.value(), Some(expected_value), "node value for {key}");
    assert!(!runs.is_empty(), "expected TextRun children for {key}");

    let mut joined = String::new();
    for (idx, (_, run)) in runs.iter().enumerate() {
        let val = run.value().expect("TextRun has value");
        joined.push_str(val);
        let lengths = run.character_lengths();
        let positions = run.character_positions().expect("character_positions");
        let widths = run.character_widths().expect("character_widths");
        let word_starts = run.word_starts();
        assert_eq!(positions.len(), lengths.len(), "positions len on run {idx}");
        assert_eq!(widths.len(), lengths.len(), "widths len on run {idx}");
        let mut acc = 0usize;
        for &len in lengths {
            acc += usize::from(len);
            assert!(val.is_char_boundary(acc), "non-boundary {acc} in {val:?}");
        }
        assert_eq!(acc, val.len(), "lengths sum on run {idx}");
        for w in word_starts.windows(2) {
            assert!(w[0] < w[1], "word_starts ascending on run {idx}: {word_starts:?}");
        }
        for &ws in word_starts {
            assert!((ws as usize) < lengths.len(), "word_start {ws} out of bounds on run {idx}");
        }
        if idx == 0 {
            assert!(!word_starts.contains(&0), "run 0 must not have word_start 0");
        }
    }
    assert_eq!(joined, expected_value, "joined TextRuns match node value");

    let i = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .expect("node index");
    let (content, lines) = rt.core().a11y_lines(i).expect("a11y_lines");
    assert_eq!(lines.len(), runs.len());
    for (k, l) in lines.iter().enumerate() {
        for c in 0..l.lengths.len() {
            let b = runs::byte_at(&lines, k, c).expect("byte_at");
            assert!(content.is_char_boundary(b));
            let (pk, pc) = runs::position(&lines, b).expect("position");
            let first_c = l
                .raw_offsets
                .as_ref()
                .map_or(c, |m| m.partition_point(|&x| x < b));
            assert_eq!((pk, pc), (k, first_c));
        }
    }
    let last = lines.len() - 1;
    assert_eq!(
        runs::byte_at(&lines, last, lines[last].lengths.len()),
        Some(content.len())
    );
    assert_eq!(
        runs::position(&lines, content.len()),
        Some((last, lines[last].lengths.len()))
    );
}

#[test]
fn spellcheck_skip_and_pills_filter_paint_and_accesskit_runs() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct State {
        edit: TextEdit,
        skip: Vec<Range<usize>>,
    }
    let mut edit = TextEdit::new("Alicja wrnog m8i-8xlarge").rich();
    edit.replace_with_pill(0..6, "user:alicja", "Alicja");
    let code_start = edit.text.find("m8i-8xlarge").unwrap();
    let code_range = code_start..edit.text.len();

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(480.0, 120.0).child(
            text_input(&s.edit, style())
                .key("composer")
                .label("Composer")
                .w(460.0)
                .h(80.0)
                .spellcheck(true)
                .spellcheck_skip(s.skip.clone())
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        State { edit, skip: vec![code_range] },
        view,
        (480.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    let snap = rt.frame_snapshot(0.0);

    // Only "wrnog" draws a spelling marker ("Alicja" pill and "m8i-8xlarge" skip are excluded).
    assert_eq!(spelling_fill_count(&snap, "composer"), 1);

    // AccessKit splits the line into 3 linked TextRuns with `is_spelling_error` only on "wrnog".
    assert_split_run_invariants(&rt, "composer", "Alicja wrnog m8i-8xlarge");
    let tree = rt.accessibility_tree();
    let (_, runs) = text_runs_for(&tree, "composer");
    let summary: Vec<(&str, bool)> = runs
        .iter()
        .map(|(_, r)| (r.value().unwrap_or_default(), r.is_spelling_error()))
        .collect();
    assert_eq!(
        summary,
        vec![("Alicja ", false), ("wrnog", true), (" m8i-8xlarge", false)]
    );
    assert_eq!(runs[0].1.previous_on_line(), None);
    assert_eq!(runs[0].1.next_on_line(), Some(runs[1].0));
    assert_eq!(runs[1].1.previous_on_line(), Some(runs[0].0));
    assert_eq!(runs[1].1.next_on_line(), Some(runs[2].0));
    assert_eq!(runs[2].1.previous_on_line(), Some(runs[1].0));
    assert_eq!(runs[2].1.next_on_line(), None);

    // `accessibility_json()` surfaces `spellingErrors` for the field; full run dump marks the run.
    let json = rt.accessibility_json();
    let field_json = find_json(&json, "composer").expect("composer in accessibility_json");
    assert_eq!(field_json["spellingErrors"], serde_json::json!(["wrnog"]));

    let full_json = dump::json(&tree, true);
    let full_field = find_json(&full_json, "composer").expect("composer in full dump");
    let run_states: Vec<(&str, bool)> = full_field["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let val = c["value"].as_str().unwrap_or_default();
            let err = c
                .get("states")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|s| s == "spelling-error"));
            (val, err)
        })
        .collect();
    assert_eq!(
        run_states,
        vec![("Alicja ", false), ("wrnog", true), (" m8i-8xlarge", false)]
    );
}

#[test]
fn spellcheck_skip_builder_normalization_multiline_and_incremental_a11y_update() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    // Non-input element is a zero-allocation no-op.
    let plain = text("wrnog").spellcheck_skip([0..5]);
    assert!(plain.cold.get().is_none(), "non-input spellcheck_skip must not allocate ElCold");

    // UTF-8 boundary filtering, clamping, and overlapping/adjacent merging.
    let utf8_edit = TextEdit::new("é wrnog ok");
    let el = text_input(&utf8_edit, style())
        .spellcheck(true)
        .spellcheck_skip([
            1..5,       // non-char-boundary start inside 'é' -> ignored
            3..3,       // empty -> ignored
            0..2,       // 'é'
            2..5,       // touching -> merges to 0..5
            4..999,     // overlapping + out-of-bounds -> clamps and merges to 0..len
        ]);
    let skip = &el.cold.get().unwrap().input.as_deref().unwrap().spellcheck_skip;
    assert_eq!(skip.as_slice(), &[(0, utf8_edit.text.len() as u32)]);

    // Multi-line field + incremental `a11y_update` when skip ranges or spellcheck toggle changes.
    struct State {
        edit: TextEdit,
        spellcheck: bool,
        skip_second: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut field = text_input(&s.edit, style())
            .key("notes")
            .label("Notes")
            .w(420.0)
            .h(120.0)
            .spellcheck(s.spellcheck)
            .on_edit(|s: &mut State| &mut s.edit);
        if s.skip_second {
            let start = s.edit.text.find("anotherr").unwrap();
            field = field.spellcheck_skip_range(start..start + "anotherr".len());
        }
        col().size(440.0, 140.0).child(field)
    }

    let mut rt = Runtime::new(
        State {
            edit: TextEdit::new("First mispelled line\nSecond anotherr line"),
            spellcheck: true,
            skip_second: false,
        },
        view,
        (440.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    let snap1 = rt.frame_snapshot(0.0);
    let _ = rt.a11y_update();
    assert_eq!(spelling_fill_count(&snap1, "notes"), 2);
    assert_split_run_invariants(&rt, "notes", "First mispelled line\nSecond anotherr line");
    assert_eq!(
        find_json(&rt.accessibility_json(), "notes").unwrap()["spellingErrors"],
        serde_json::json!(["mispelled", "anotherr"])
    );

    // Skipping the second misspelled word updates both snapshot and incremental AccessKit update.
    rt.state.skip_second = true;
    rt.invalidate();
    let snap2 = rt.frame_snapshot(1.0 / 60.0);
    let delta = rt.a11y_update().expect("changing spellcheck_skip must emit a11y update");
    assert!(!delta.nodes.is_empty());
    assert_eq!(spelling_fill_count(&snap2, "notes"), 1);
    assert_eq!(
        find_json(&rt.accessibility_json(), "notes").unwrap()["spellingErrors"],
        serde_json::json!(["mispelled"])
    );

    // Turning spellcheck off clears all spelling-error runs cleanly.
    rt.state.spellcheck = false;
    rt.invalidate();
    let snap3 = rt.frame_snapshot(1.0 / 60.0);
    let delta_off = rt.a11y_update().expect("disabling spellcheck must emit a11y update");
    assert!(!delta_off.nodes.is_empty());
    assert_eq!(spelling_fill_count(&snap3, "notes"), 0);
    assert!(
        find_json(&rt.accessibility_json(), "notes")
            .unwrap()
            .get("spellingErrors")
            .is_none()
    );
}

#[test]
fn spellcheck_secure_field_never_leaks_marks_or_a11y_spelling() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct State {
        first: TextEdit,
        second: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(400.0, 140.0)
            .child(
                text_input(&s.first, style())
                    .key("sec-a")
                    .label("Password A")
                    .w(360.0)
                    .h(40.0)
                    .single_line()
                    .secure()
                    .spellcheck(true)
                    .on_edit(|s: &mut State| &mut s.first),
            )
            .child(
                text_input(&s.second, style())
                    .key("sec-b")
                    .label("Password B")
                    .w(360.0)
                    .h(40.0)
                    .single_line()
                    .spellcheck(true)
                    .secure()
                    .on_edit(|s: &mut State| &mut s.second),
            )
    }

    let mut rt = Runtime::new(
        State {
            first: TextEdit::new("wrnog secretword"),
            second: TextEdit::new("wrnog secretword").secure(),
        },
        view,
        (400.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    let snap = rt.frame_snapshot(0.0);

    for key in ["sec-a", "sec-b"] {
        assert_eq!(spelling_fill_count(&snap, key), 0, "{key} must draw zero spelling marks");
    }

    let tree = rt.accessibility_tree();
    assert!(
        tree.nodes.iter().all(|(_, n)| !n.is_spelling_error()),
        "secure fields must never emit any is_spelling_error AccessKit node"
    );
    for key in ["sec-a", "sec-b"] {
        let (_, runs) = text_runs_for(&tree, key);
        assert!(runs.is_empty(), "{key} must emit no TextRun children");
    }

    let json_text = rt.accessibility_json().to_string();
    let full_text = dump::json(&tree, true).to_string();
    for dumped in [&json_text, &full_text] {
        assert!(!dumped.contains("wrnog"), "secure dump leaked text: {dumped}");
        assert!(!dumped.contains("secretword"), "secure dump leaked text: {dumped}");
        assert!(!dumped.contains("spellingErrors"), "secure dump leaked spellingErrors: {dumped}");
        assert!(!dumped.contains("spelling-error"), "secure dump leaked spelling-error: {dumped}");
    }
}

#[test]
fn spellcheck_inside_secure_container_never_emits_marks_or_menu_suggestions() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 120.0).secure().child(
            text_input(&s.edit, style())
                .key("nested-sec")
                .label("Nested Secret")
                .w(360.0)
                .h(60.0)
                .spellcheck(true)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("wrnog secretword");
    edit.focused = true;
    edit.set_selection(0, "wrnog".len());
    let mut rt = Runtime::new(State { edit }, view, (400.0, 120.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    let snap = rt.frame_snapshot(0.0);

    // Zero spelling underline fills in paint / `frame_snapshot`.
    assert_eq!(
        spelling_fill_count(&snap, "nested-sec"),
        0,
        "spellchecked field inside col().secure() must draw zero spelling marks"
    );

    // Zero spelling ranges in a11y helper or emitted AccessKit nodes.
    let idx = rt
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("nested-sec"))
        .expect("nested-sec node");
    assert!(
        super::spelling::field_display_misspelled(
            rt.core().semantic_view(),
            idx,
            "wrnog secretword"
        )
        .is_empty(),
        "field_display_misspelled must return empty inside col().secure()"
    );
    let tree = rt.accessibility_tree();
    assert!(
        tree.nodes.iter().all(|(_, n)| !n.is_spelling_error()),
        "spellchecked field inside col().secure() must never emit is_spelling_error"
    );
    let json_text = rt.accessibility_json().to_string();
    assert!(
        !json_text.contains("spellingErrors"),
        "secure container dump leaked spellingErrors: {json_text}"
    );

    // Field context menu on the selected misspelled word offers zero spelling items or suggestions.
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let menu = rt.popup_menu().expect("field menu opens inside secure container");
    let ids: Vec<&str> = menu
        .entries()
        .iter()
        .filter_map(|e| match e {
            PopupEntry::Item(it) => Some(it.id()),
            _ => None,
        })
        .collect();
    assert!(
        !ids.contains(&"learn-spelling"),
        "secure container must not offer Learn Spelling: {ids:?}"
    );
    assert!(
        !ids.contains(&"no-guesses"),
        "secure container must not offer No Guesses: {ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.starts_with("suggestion-")),
        "secure container must not offer spelling suggestions: {ids:?}"
    );
    assert!(
        menu.find("copy").is_some_and(|it| !it.is_enabled()),
        "Copy must stay disabled inside secure container: {ids:?}"
    );
    rt.resolve_popup(None).expect("dismiss secure container field menu");
}

#[test]
fn spellcheck_typing_pause_suppresses_a11y_until_settled() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 100.0).child(
            text_input(&s.edit, style())
                .key("draft")
                .label("Draft")
                .w(380.0)
                .h(60.0)
                .spellcheck(true)
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = TextEdit::new("wrno");
    edit.focused = true;
    edit.set_caret(4);
    let mut rt = Runtime::new(State { edit }, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.a11y_activate("Test");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    // User finishes typing "wrnog" with caret inside the word: pause hides it from paint and a11y.
    rt.state.edit.text = "wrnog".into();
    rt.state.edit.set_caret(5);
    rt.invalidate();
    let snap_typing = rt.frame_snapshot(0.1);
    let _ = rt.a11y_update();
    assert_eq!(spelling_fill_count(&snap_typing, "draft"), 0);
    assert!(
        find_json(&rt.accessibility_json(), "draft")
            .unwrap()
            .get("spellingErrors")
            .is_none(),
        "word currently being typed must not report spelling error during typing pause"
    );

    // After the 1.0s typing pause settles, both paint and incremental a11y report "wrnog".
    let snap_settled = rt.frame_snapshot(1.1);
    let delta = rt.a11y_update().expect("settling typing pause must emit a11y update");
    assert!(!delta.nodes.is_empty());
    assert_eq!(spelling_fill_count(&snap_settled, "draft"), 1);
    assert_eq!(
        find_json(&rt.accessibility_json(), "draft").unwrap()["spellingErrors"],
        serde_json::json!(["wrnog"])
    );
}

#[test]
fn spellcheck_field_menu_skips_excluded_ranges_and_pills() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    struct State {
        edit: TextEdit,
        skip: Range<usize>,
    }
    let mut edit = TextEdit::new("Alicja wrnog m8i-8xlarge").rich();
    edit.replace_with_pill(0..6, "user:alicja", "Alicja");
    edit.focused = true;
    let code_start = edit.text.find("m8i-8xlarge").unwrap();
    let skip = code_start..edit.text.len();

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(480.0, 100.0).child(
            text_input(&s.edit, style())
                .key("box")
                .label("Box")
                .w(460.0)
                .h(60.0)
                .spellcheck(true)
                .spellcheck_skip([s.skip.clone()])
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(State { edit, skip }, view, (480.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Select the skipped code token and open the field menu: no Learn Spelling.
    let code_start = rt.state.edit.text.find("m8i-8xlarge").unwrap();
    rt.state.edit.set_selection(code_start, rt.state.edit.text.len());
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let menu_skip = rt.popup_menu().expect("field menu opens for skipped range");
    assert!(menu_skip.find("learn-spelling").is_none(), "skipped range must not offer Learn Spelling");
    rt.resolve_popup(None).expect("dismiss skip menu");

    // Select the pill token: no Learn Spelling.
    rt.state.edit.set_selection(0, 6);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let menu_pill = rt.popup_menu().expect("field menu opens for pill");
    assert!(menu_pill.find("learn-spelling").is_none(), "pill range must not offer Learn Spelling");
    rt.resolve_popup(None).expect("dismiss pill menu");

    // Select the unskipped misspelled word "wrnog": Learn Spelling IS offered.
    let wrnog_start = rt.state.edit.text.find("wrnog").unwrap();
    rt.state.edit.set_selection(wrnog_start, wrnog_start + "wrnog".len());
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(1.0 / 60.0);
    let menu_err = rt.popup_menu().expect("field menu opens for misspelled word");
    assert!(menu_err.find("learn-spelling").is_some(), "unskipped misspelled word must offer Learn Spelling");
    rt.resolve_popup(None).expect("dismiss error menu");
}

fn long_field_line_nodes<'a>(
    tree: &'a rune_a11y::TreeUpdate,
    key: &str,
) -> (&'a AkNode, Vec<(AkId, &'a AkNode)>) {
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"));
    let box_node = node
        .children()
        .iter()
        .find_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(_, n)| n))
        .filter(|n| n.class_name() == Some("\x1frune-lines"))
        .unwrap_or_else(|| panic!("missing \x1frune-lines container under `{key}`"));
    let lines = box_node
        .children()
        .iter()
        .filter_map(|cid| tree.nodes.iter().find(|(id, _)| id == cid).map(|(id, n)| (*id, n)))
        .filter(|(_, n)| n.class_name() == Some("\x1frune-line"))
        .collect();
    (node, lines)
}

#[test]
fn spellcheck_long_field_over_64kib_and_elided_field_stay_in_sync() {
    let _guard = crate::spell::with_test_misspelled(fake_checker);

    // 1. > 64 KiB field: visible "wrnog" splits the windowed `\x1frune-line` and syncs with paint.
    struct LongState {
        edit: TextEdit,
        skip: Vec<Range<usize>>,
    }
    fn long_view(s: &LongState, _: &mut Cx<LongState>) -> El {
        col().size(440.0, 140.0).child(
            text_input(&s.edit, style())
                .key("big")
                .label("Big")
                .w(420.0)
                .h(120.0)
                .spellcheck(true)
                .spellcheck_skip(s.skip.clone())
                .on_edit(|s: &mut LongState| &mut s.edit),
        )
    }

    let mut body = String::from("Hello wrnog world\n");
    body.push_str(&"clean filler line of text\n".repeat(2600));
    body.push_str("tail anotherr line");
    assert!(body.len() > super::RUN_MAX_BYTES);

    let mut rt = Runtime::new(
        LongState { edit: TextEdit::new(body), skip: Vec::new() },
        long_view,
        (440.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("Test");
    let snap = rt.frame_snapshot(0.0);
    let _ = rt.a11y_update();
    let idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("big")).unwrap();
    assert!(rt.core().a11y_uses_long_field(idx), "> 64 KiB field must use long-field path");
    assert_eq!(spelling_fill_count(&snap, "big"), 1, "only visible wrnog draws a spelling mark");

    let tree = rt.accessibility_tree();
    assert!(!tree.nodes.iter().any(|(_, n)| n.role() == Role::TextRun));
    let (big_node, lines) = long_field_line_nodes(&tree, "big");
    let big_val = big_node.value().expect("long field value");
    let err_segs: Vec<(&AkNode, &str)> = lines
        .iter()
        .filter(|(_, n)| n.is_spelling_error())
        .map(|(_, n)| {
            let (a, b) = n.author_id().and_then(|s| s.split_once(':')).expect("line byte span");
            let (a, b) = (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap());
            (*n, &big_val[a..b])
        })
        .collect();
    assert_eq!(err_segs.len(), 1);
    assert_eq!(err_segs[0].1, "wrnog");
    assert!(err_segs[0].0.previous_on_line().is_some());
    assert!(err_segs[0].0.next_on_line().is_some());
    assert_eq!(
        find_json(&rt.accessibility_json(), "big").unwrap()["spellingErrors"],
        serde_json::json!(["wrnog"])
    );

    // Skipping "wrnog" invalidates `lines_box_print` incrementally and clears marks + a11y error.
    rt.state.skip = vec![6..11];
    rt.invalidate();
    let snap2 = rt.frame_snapshot(1.0 / 60.0);
    assert!(rt.a11y_update().is_some(), "skipping long-field word must emit a11y update");
    assert_eq!(spelling_fill_count(&snap2, "big"), 0);
    assert!(rt.accessibility_tree().nodes.iter().all(|(_, n)| !n.is_spelling_error()));

    // 2. Elided field: visible "wrnog" before ellipsis is marked; cut "anotherr" is omitted.
    struct ElidedState {
        edit: TextEdit,
    }
    fn elided_view(s: &ElidedState, _: &mut Cx<ElidedState>) -> El {
        let mut field = text_input(&s.edit, style())
            .key("trunc")
            .label("Truncated")
            .w(140.0)
            .h(32.0)
            .spellcheck(true)
            .on_edit(|s: &mut ElidedState| &mut s.edit);
        if let Some(t) = &mut field.text {
            t.wrap = false;
            t.truncate = true;
        }
        col().size(200.0, 60.0).child(field)
    }

    let mut ert = Runtime::new(
        ElidedState {
            edit: TextEdit::new("wrnog visible extra filler text before anotherr hidden tail"),
        },
        elided_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    ert.a11y_activate("Test");
    let esnap = ert.frame_snapshot(0.0);
    let eidx = ert.tree.nodes.iter().position(|n| n.key.as_deref() == Some("trunc")).unwrap();
    assert!(ert.tree.nodes[eidx].elided.is_some(), "overflowing truncated field must elide");
    assert!(ert.core().a11y_uses_long_field(eidx));
    assert_eq!(spelling_fill_count(&esnap, "trunc"), 1, "only visible wrnog paints on elided field");

    let etree = ert.accessibility_tree();
    let (enode, elines) = long_field_line_nodes(&etree, "trunc");
    let eval = enode.value().expect("elided field value");
    let e_errs: Vec<&str> = elines
        .iter()
        .filter(|(_, n)| n.is_spelling_error())
        .map(|(_, n)| {
            let (a, b) = n.author_id().and_then(|s| s.split_once(':')).expect("elided line span");
            let (a, b) = (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap());
            &eval[a..b]
        })
        .collect();
    assert_eq!(e_errs, vec!["wrnog"]);
    assert_eq!(
        find_json(&ert.accessibility_json(), "trunc").unwrap()["spellingErrors"],
        serde_json::json!(["wrnog"])
    );
}

#[test]
fn vendored_adapters_map_is_spelling_error_and_preserve_size_budgets() {
    const MACOS_NODE_TEXT: &str = include_str!("../../../../rune-a11y/src/macos/node/text.rs");
    const WIN_TEXT: &str = include_str!("../../../../../vendor/accesskit_windows/src/text.rs");
    const WIN_UTIL: &str = include_str!("../../../../../vendor/accesskit_windows/src/util.rs");
    const WIN_PATCH: &str = include_str!("../../../../../vendor/accesskit_windows.patch");
    const ATSPI_ATTRS: &str =
        include_str!("../../../../../vendor/accesskit_atspi_common/src/text_attributes.rs");
    const ATSPI_NODE: &str =
        include_str!("../../../../../vendor/accesskit_atspi_common/src/node.rs");
    const ATSPI_PATCH: &str =
        include_str!("../../../../../vendor/accesskit_atspi_common.patch");

    for (src, patch, needle) in [

        (WIN_TEXT, WIN_PATCH, "UIA_AnnotationTypesAttributeId"),
        (WIN_TEXT, WIN_PATCH, "AnnotationType_SpellingError"),
        (WIN_UTIL, WIN_PATCH, "pub(crate) struct AnnotationTypes"),
        (ATSPI_ATTRS, ATSPI_PATCH, "\"invalid\" => invalid"),
        (ATSPI_NODE, ATSPI_PATCH, "want_spelling"),
    ] {
        assert!(src.contains(needle), "vendored adapter missing `{needle}`");
        assert!(patch.contains(needle), "vendored patch missing `{needle}`");
    }

    for needle in [
        "NSAccessibilityMarkedMisspelledTextAttribute",
        "NSAccessibilityMisspelledTextAttribute",
    ] {
        assert!(MACOS_NODE_TEXT.contains(needle), "crates/rune-a11y/src/macos/node/text.rs missing `{needle}`");
    }

    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136, "Node must remain strictly 136 bytes");
    assert!(std::mem::size_of::<crate::Tx>() <= 400, "Tx must remain <= 400 bytes");
}